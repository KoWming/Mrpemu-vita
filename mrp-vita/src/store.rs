//! Online MRP App Store integration supporting three independent sources:
//! 1. mrpweb.gddhy.net (大黄鸭商店)
//! 2. vmrp.github.io (VMRP社区)
//! 3. flymrp.zixing.fun (flymrp掌上游戏)
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreItem {
    pub id: String,
    pub title: String,
    pub vendor: String,
    pub filename: String,
    pub size_text: String,
    pub screen: String,
    pub description: String,
    pub download_url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreQueryResult {
    pub source: String,
    pub items: Vec<StoreItem>,
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
    pub total_pages: usize,
}

static STORE_MEMORY_CACHE: Mutex<Option<HashMap<String, Arc<Vec<StoreItem>>>>> = Mutex::new(None);

#[cfg(target_os = "vita")]
extern "C" {
    fn mrp_net_init() -> std::os::raw::c_int;
    fn mrp_http_get(
        url: *const std::os::raw::c_char,
        out_buf: *mut *mut std::os::raw::c_void,
        out_len: *mut usize,
        status_code: *mut std::os::raw::c_long,
        err_buf: *mut std::os::raw::c_char,
        err_len: usize,
    ) -> std::os::raw::c_int;
    fn mrp_http_post(
        url: *const std::os::raw::c_char,
        body: *const std::os::raw::c_void,
        body_len: usize,
        content_type: *const std::os::raw::c_char,
        host_header: *const std::os::raw::c_char,
        out_buf: *mut *mut std::os::raw::c_void,
        out_len: *mut usize,
        status_code: *mut std::os::raw::c_long,
        err_buf: *mut std::os::raw::c_char,
        err_len: usize,
    ) -> std::os::raw::c_int;
    fn mrp_http_download_file(
        url: *const std::os::raw::c_char,
        dest_path: *const std::os::raw::c_char,
        out_len: *mut usize,
        status_code: *mut std::os::raw::c_long,
        err_buf: *mut std::os::raw::c_char,
        err_len: usize,
    ) -> std::os::raw::c_int;
    fn mrp_net_free(buf: *mut std::os::raw::c_void);
}

/// Initialize the PS Vita network stack (`SceNet` + `SceNetCtl`) so both libcurl
/// and Mythroad guest TCP/DNS sockets work even before opening the online store.
pub fn ensure_vita_net_init() -> Result<(), String> {
    #[cfg(target_os = "vita")]
    {
        let rc = unsafe { mrp_net_init() };
        if rc != 0 {
            return Err(format!("PS Vita 网络初始化失败 ({rc})"));
        }
    }
    Ok(())
}

#[cfg(target_os = "vita")]
pub fn http_get(url: &str) -> Result<Vec<u8>, String> {
    use std::ffi::CString;

    let url_c = CString::new(url).map_err(|e| e.to_string())?;
    let mut out_buf: *mut std::os::raw::c_void = std::ptr::null_mut();
    let mut out_len: usize = 0;
    let mut status_code: std::os::raw::c_long = 0;
    let mut err_buf = [0u8; 256];

    let ret = unsafe {
        mrp_http_get(
            url_c.as_ptr(),
            &mut out_buf,
            &mut out_len,
            &mut status_code,
            err_buf.as_mut_ptr() as *mut _,
            err_buf.len(),
        )
    };

    if ret != 0 {
        let err_msg = std::str::from_utf8(&err_buf)
            .unwrap_or("")
            .trim_matches('\0')
            .trim();
        return Err(if err_msg.is_empty() {
            format!("HTTP request failed with code {ret}")
        } else {
            err_msg.to_string()
        });
    }

    if out_buf.is_null() || out_len == 0 {
        if !out_buf.is_null() {
            unsafe { mrp_net_free(out_buf) };
        }
        return Err("empty response".into());
    }

    let bytes = unsafe { std::slice::from_raw_parts(out_buf as *const u8, out_len).to_vec() };
    unsafe { mrp_net_free(out_buf) };

    Ok(bytes)
}

#[cfg(not(target_os = "vita"))]
pub fn http_get(url: &str) -> Result<Vec<u8>, String> {
    use std::process::Command;
    let output = Command::new("curl")
        .args(["-4", "-sL", "--max-time", "30", url])
        .output()
        .map_err(|e| format!("curl execution error: {e}"))?;
    if !output.status.success() {
        return Err(format!("curl failed with status {:?}", output.status.code()));
    }
    if output.stdout.is_empty() {
        return Err("empty response".into());
    }
    Ok(output.stdout)
}

#[cfg(target_os = "vita")]
pub fn http_post_binary(
    url: &str,
    content_type: &str,
    host_header: Option<&str>,
    body: &[u8],
) -> Result<Vec<u8>, String> {
    use std::ffi::CString;

    let url_c = CString::new(url).map_err(|e| e.to_string())?;
    let ct_c = CString::new(content_type).map_err(|e| e.to_string())?;
    let host_c = host_header
        .map(CString::new)
        .transpose()
        .map_err(|e| e.to_string())?;
    let mut out_buf: *mut std::os::raw::c_void = std::ptr::null_mut();
    let mut out_len: usize = 0;
    let mut status_code: std::os::raw::c_long = 0;
    let mut err_buf = [0u8; 256];

    let ret = unsafe {
        mrp_http_post(
            url_c.as_ptr(),
            body.as_ptr() as *const std::os::raw::c_void,
            body.len(),
            ct_c.as_ptr(),
            host_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
            &mut out_buf,
            &mut out_len,
            &mut status_code,
            err_buf.as_mut_ptr() as *mut _,
            err_buf.len(),
        )
    };

    if ret != 0 {
        let err_msg = std::str::from_utf8(&err_buf)
            .unwrap_or("")
            .trim_matches('\0')
            .trim();
        return Err(if err_msg.is_empty() {
            format!("HTTP POST failed ({ret})")
        } else {
            err_msg.to_owned()
        });
    }

    if out_buf.is_null() || out_len == 0 {
        if !out_buf.is_null() {
            unsafe { mrp_net_free(out_buf) };
        }
        return Err("empty HTTP response".into());
    }

    let bytes = unsafe { std::slice::from_raw_parts(out_buf as *const u8, out_len).to_vec() };
    unsafe { mrp_net_free(out_buf) };
    decompress_gzip_if_needed(&bytes)
}

#[cfg(not(target_os = "vita"))]
pub fn http_post_binary(
    url: &str,
    content_type: &str,
    host_header: Option<&str>,
    body: &[u8],
) -> Result<Vec<u8>, String> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
    use std::time::Duration;

    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("仅支持 http:// 协议地址: {url}"))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h,
            p.parse::<u16>()
                .map_err(|_| format!("HTTP 端口无效: {p}"))?,
        ),
        None => (authority, 80u16),
    };
    if host.is_empty() || port == 0 {
        return Err(format!("HTTP 地址无效: {url}"));
    }

    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS 解析 {host}:{port} 失败: {e}"))?
        .collect();
    let target = addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .ok_or_else(|| format!("未解析到服务器地址: {host}:{port}"))?;

    let mut stream = TcpStream::connect_timeout(&target, Duration::from_secs(8))
        .map_err(|e| format!("连接 {target} 失败: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));

    let effective_host = host_header.unwrap_or(authority);
    let req_head = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: {effective_host}\r\n\
         User-Agent: Apache-HttpClient/UNAVAILABLE (java 1.4)\r\n\
         Accept: */*\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Connection: Close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(req_head.as_bytes())
        .and_then(|()| stream.write_all(body))
        .and_then(|()| stream.flush())
        .map_err(|e| format!("发送 HTTP 请求失败: {e}"))?;

    let mut raw = Vec::with_capacity(512);
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("读取 HTTP 响应失败: {e}"))?;

    let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("HTTP 响应缺少头部边界".into());
    };
    let head_str = String::from_utf8_lossy(&raw[..hdr_end]);
    let mut lines = head_str.lines();
    let status_line = lines.next().unwrap_or("");
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("HTTP 状态行无效: {status_line}"))?;
    if !(200..300).contains(&status_code) {
        return Err(format!("HTTP 状态码异常: {status_code}"));
    }

    let is_chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let payload_slice = &raw[hdr_end + 4..];
    let payload = if is_chunked {
        decode_http_chunked(payload_slice)?
    } else {
        payload_slice.to_vec()
    };
    if payload.is_empty() {
        return Err("HTTP 响应体为空".into());
    }
    decompress_gzip_if_needed(&payload)
}

#[cfg(not(target_os = "vita"))]
fn decode_http_chunked(mut src: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let Some(crlf) = src.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_hex = std::str::from_utf8(&src[..crlf])
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len =
            usize::from_str_radix(size_hex, 16).map_err(|_| "chunked 长度解析失败".to_owned())?;
        src = &src[crlf + 2..];
        if chunk_len == 0 {
            break;
        }
        if src.len() < chunk_len {
            return Err("chunked 响应截断".into());
        }
        out.extend_from_slice(&src[..chunk_len]);
        src = &src[chunk_len..];
        if src.starts_with(b"\r\n") {
            src = &src[2..];
        }
    }
    Ok(out)
}

fn decompress_gzip_if_needed(bytes: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Read;
    if bytes.len() > 2 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        let mut decoder = flate2::read::GzDecoder::new(bytes);
        let mut out = Vec::new();
        decoder.read_to_end(&mut out).map_err(|e| format!("gzip decompress failed: {e}"))?;
        Ok(out)
    } else {
        Ok(bytes.to_vec())
    }
}

fn parse_gddhy(json_bytes: &[u8]) -> Result<Vec<StoreItem>, String> {
    #[derive(Deserialize)]
    struct RawItem {
        #[serde(default)]
        id: serde_json::Value,
        #[serde(default)]
        label: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        vendor: String,
        #[serde(default)]
        size: String,
        #[serde(default)]
        scr: String,
        #[serde(default)]
        detail: String,
        #[serde(default)]
        down: String,
    }
    let raw: Vec<RawItem> = serde_json::from_slice(json_bytes).map_err(|e| e.to_string())?;
    let items = raw.into_iter().filter_map(|r| {
        if r.down.is_empty() { return None; }
        let filename = if !r.name.is_empty() {
            r.name
        } else {
            r.down.split('/').last().unwrap_or("game.mrp").to_string()
        };
        let down_url = if r.down.starts_with("http") {
            r.down
        } else {
            format!("https://mrpstore.gddhy.net{}", r.down)
        };
        let id_str = match r.id {
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::String(s) => s,
            _ => filename.clone(),
        };
        Some(StoreItem {
            id: id_str,
            title: if !r.label.is_empty() { r.label } else { filename.clone() },
            vendor: r.vendor,
            filename,
            size_text: r.size,
            screen: r.scr,
            description: r.detail,
            download_url: down_url,
        })
    }).collect();
    Ok(items)
}

fn parse_vmrp(ndjson_bytes: &[u8]) -> Result<Vec<StoreItem>, String> {
    #[derive(Deserialize)]
    struct RawItem {
        #[serde(default)]
        _id: String,
        #[serde(default, rename = "DisplayName")]
        display_name: String,
        #[serde(default, rename = "FileName")]
        file_name: String,
        #[serde(default, rename = "Vendor")]
        vendor: String,
        #[serde(default, rename = "Desc")]
        desc: String,
        #[serde(default, rename = "MrpTotalLen")]
        total_len: u64,
        #[serde(default, rename = "ScreenWidth")]
        screen_w: u32,
        #[serde(default, rename = "ScreenHeight")]
        screen_h: u32,
        #[serde(default)]
        file: String,
    }

    let text = std::str::from_utf8(ndjson_bytes).map_err(|e| e.to_string())?;
    let mut items = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() { continue; }
        if let Ok(r) = serde_json::from_str::<RawItem>(line) {
            let filename = if !r.file.is_empty() { r.file } else { r.file_name };
            if filename.is_empty() { continue; }
            let down_url = format!("https://vmrp.github.io/public/mrps/{filename}");
            let size_kb = r.total_len / 1024;
            let size_text = if size_kb > 0 { format!("{size_kb} KB") } else { format!("{} B", r.total_len) };
            let screen = if r.screen_w > 0 && r.screen_h > 0 {
                format!("{}x{}", r.screen_w, r.screen_h)
            } else {
                "240x320".to_string()
            };
            items.push(StoreItem {
                id: if !r._id.is_empty() { r._id } else { filename.clone() },
                title: if !r.display_name.is_empty() { r.display_name } else { filename.clone() },
                vendor: r.vendor,
                filename,
                size_text,
                screen,
                description: r.desc,
                download_url: down_url,
            });
        }
    }
    Ok(items)
}

fn parse_flymrp(json_bytes: &[u8]) -> Result<Vec<StoreItem>, String> {
    #[derive(Deserialize)]
    struct RawItem {
        #[serde(default)]
        id: serde_json::Value,
        #[serde(default)]
        label: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        vendor: String,
        #[serde(default)]
        size: String,
        #[serde(default)]
        scr: String,
        #[serde(default)]
        detail: String,
        #[serde(default)]
        down: String,
    }
    let raw: Vec<RawItem> = serde_json::from_slice(json_bytes).map_err(|e| e.to_string())?;
    let items = raw.into_iter().filter_map(|r| {
        if r.down.is_empty() { return None; }
        let filename = if !r.name.is_empty() {
            r.name
        } else {
            r.down.split('/').last().unwrap_or("game.mrp").to_string()
        };
        let down_url = if r.down.starts_with("http") {
            r.down
        } else {
            format!("http://flymrp.zixing.fun/blob{}", r.down)
        };
        let id_str = match r.id {
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::String(s) => s,
            _ => filename.clone(),
        };
        Some(StoreItem {
            id: id_str,
            title: if !r.label.is_empty() { r.label } else { filename.clone() },
            vendor: r.vendor,
            filename,
            size_text: r.size,
            screen: r.scr,
            description: r.detail,
            download_url: down_url,
        })
    }).collect();
    Ok(items)
}

#[cfg(target_os = "vita")]
fn http_download_to_file(url: &str, dest_path: &Path) -> Result<usize, String> {
    use std::ffi::CString;

    let url_c = CString::new(url).map_err(|e| e.to_string())?;
    let path_str = dest_path.to_str().ok_or_else(|| "invalid UTF-8 destination path".to_string())?;
    let path_c = CString::new(path_str).map_err(|e| e.to_string())?;
    let mut out_len: usize = 0;
    let mut status_code: std::os::raw::c_long = 0;
    let mut err_buf = [0u8; 256];

    let ret = unsafe {
        mrp_http_download_file(
            url_c.as_ptr(),
            path_c.as_ptr(),
            &mut out_len,
            &mut status_code,
            err_buf.as_mut_ptr() as *mut _,
            err_buf.len(),
        )
    };
    if ret != 0 {
        let _ = std::fs::remove_file(dest_path);
        let err_msg = std::str::from_utf8(&err_buf)
            .unwrap_or("")
            .trim_matches('\0')
            .trim();
        return Err(if err_msg.is_empty() {
            format!("HTTP download failed with code {ret}")
        } else {
            err_msg.to_string()
        });
    }
    Ok(out_len)
}

#[cfg(not(target_os = "vita"))]
fn http_download_to_file(url: &str, dest_path: &Path) -> Result<usize, String> {
    use std::process::Command;
    let dest_str = dest_path.to_str().ok_or_else(|| "invalid UTF-8 destination path".to_string())?;
    let output = Command::new("curl")
        .args(["-4", "-fsL", "--max-time", "30", "-o", dest_str, url])
        .output()
        .map_err(|e| format!("curl execution error: {e}"))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(dest_path);
        return Err(format!("curl failed with status {:?}", output.status.code()));
    }
    validate_downloaded_mrp_part(dest_path)
}

fn validate_downloaded_mrp_part(path: &Path) -> Result<usize, String> {
    use std::io::Read;
    let meta = std::fs::metadata(path).map_err(|e| format!("failed to stat downloaded file: {e}"))?;
    let len = meta.len();
    if len > 64 * 1024 * 1024 {
        let _ = std::fs::remove_file(path);
        return Err("downloaded package exceeds safety limit of 64MB".into());
    }
    if len < 16 {
        let _ = std::fs::remove_file(path);
        return Err("downloaded file is not a valid MRP package (missing MRPG header)".into());
    }
    let mut header = [0u8; 4];
    let mut file = std::fs::File::open(path).map_err(|e| format!("failed to verify downloaded file: {e}"))?;
    file.read_exact(&mut header)
        .map_err(|_| "downloaded file is not a valid MRP package (missing MRPG header)".to_string())?;
    if &header != b"MRPG" {
        let _ = std::fs::remove_file(path);
        return Err("downloaded file is not a valid MRP package (missing MRPG header)".into());
    }
    Ok(len as usize)
}

fn http_download_with_fallback(urls: &[&str], temp_path: &Path) -> Result<usize, String> {
    let mut last_err = String::new();
    for url in urls {
        let _ = std::fs::remove_file(temp_path);
        match http_download_to_file(url, temp_path) {
            Ok(len) if len >= 16 => return Ok(len),
            Ok(_) => {
                let _ = std::fs::remove_file(temp_path);
                last_err = "empty response".into();
            }
            Err(e) => {
                let _ = std::fs::remove_file(temp_path);
                last_err = e;
            }
        }
    }
    Err(format!("network fetch failed: {last_err}"))
}

fn http_get_with_fallback(urls: &[&str]) -> Result<Vec<u8>, String> {
    let mut last_err = String::new();
    for url in urls {
        match http_get(url) {
            Ok(bytes) if !bytes.is_empty() => return Ok(bytes),
            Ok(_) => last_err = "empty response".into(),
            Err(e) => last_err = e,
        }
    }
    Err(format!("network fetch failed: {last_err}"))
}

fn cache_path_for(source: &str) -> PathBuf {
    #[cfg(target_os = "vita")]
    let dir = PathBuf::from("ux0:data/Mrpemu/store");
    #[cfg(not(target_os = "vita"))]
    let dir = std::env::temp_dir().join("mrp-vita-store");
    dir.join(format!("store_cache_{source}.json"))
}

fn write_cache_file_async(cache_file: PathBuf, items: Arc<Vec<StoreItem>>) {
    let _ = std::thread::Builder::new()
        .name("mrp-store-cache".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            #[cfg(target_os = "vita")]
            unsafe {
                extern "C" {
                    fn sceKernelGetThreadId() -> i32;
                    fn sceKernelChangeThreadCpuAffinityMask(thid: i32, mask: i32) -> i32;
                    fn sceKernelChangeThreadPriority(thid: i32, priority: i32) -> i32;
                }
                let thid = sceKernelGetThreadId();
                let _ = sceKernelChangeThreadCpuAffinityMask(thid, 0x0004_0000);
                let _ = sceKernelChangeThreadPriority(thid, 132);
            }
            if let Ok(json) = serde_json::to_vec(items.as_ref()) {
                let _ = std::fs::create_dir_all(cache_file.parent().unwrap_or(Path::new(".")));
                let tmp = cache_file.with_extension("json.tmp");
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&tmp)
                {
                    let _ = f.set_len(0);
                    if f.write_all(&json).is_ok() && f.flush().is_ok() {
                        let _ = f.sync_all();
                        drop(f);
                        let _ = std::fs::rename(&tmp, &cache_file);
                    }
                }
            }
        });
}

fn load_source_from_disk_or_bundle(source: &str) -> Option<Arc<Vec<StoreItem>>> {
    let cache_file = cache_path_for(source);
    let tmp_file = cache_file.with_extension("json.tmp");
    for candidate in [&cache_file, &tmp_file] {
        if let Ok(bytes) = std::fs::read(candidate) {
            if let Ok(items) = serde_json::from_slice::<Vec<StoreItem>>(&bytes) {
                if !items.is_empty() {
                    let arc = Arc::new(items);
                    let mut guard = STORE_MEMORY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                    let map = guard.get_or_insert_with(HashMap::new);
                    map.insert(source.to_string(), Arc::clone(&arc));
                    return Some(arc);
                }
            }
        }
    }

    // On cache miss, immediately use bundled catalog for instant zero-wait store launch
    let bundled_file = match source {
        "gddhy" => Some(("gddhy_list.json.gz", "json")),
        "flymrp" => Some(("flymrp_list.json.gz", "json")),
        "vmrp" => Some(("vmrp_data.txt.gz", "txt")),
        _ => None,
    };
    if let Some((fname, kind)) = bundled_file {
        let bundled_paths = [
            format!("app0:{fname}"),
            format!("app0:/{fname}"),
            format!("data/{fname}"),
            format!("mrp-vita/data/{fname}"),
        ];
        for p in &bundled_paths {
            if let Ok(bytes) = std::fs::read(p) {
                if let Ok(decomp) = decompress_gzip_if_needed(&bytes) {
                    let parsed = if kind == "json" {
                        if source == "gddhy" {
                            parse_gddhy(&decomp)
                        } else {
                            parse_flymrp(&decomp)
                        }
                    } else {
                        parse_vmrp(&decomp)
                    };
                    if let Ok(items) = parsed {
                        if !items.is_empty() {
                            let arc = Arc::new(items);
                            {
                                let mut guard = STORE_MEMORY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                                let map = guard.get_or_insert_with(HashMap::new);
                                map.insert(source.to_string(), Arc::clone(&arc));
                            }
                            // Bundled `.gz` catalogs are ~4x smaller than uncompressed JSON on ux0:;
                            // only persist network-refreshed lists so we don't thrash ux0: on first open.
                            return Some(arc);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Pre-warm all bundled/cached store catalogs on a low-priority background thread
/// (Core 2 on PS Vita) so opening the Store or switching tabs hits RAM in <1 ms
/// instead of blocking the Core 0 UI render loop for 400–865 ms.
pub fn prewarm_bundled_sources_async() {
    let _ = std::thread::Builder::new()
        .name("mrp-store-warm".into())
        .stack_size(256 * 1024)
        .spawn(|| {
            #[cfg(target_os = "vita")]
            unsafe {
                extern "C" {
                    fn sceKernelGetThreadId() -> i32;
                    fn sceKernelChangeThreadCpuAffinityMask(thid: i32, mask: i32) -> i32;
                    fn sceKernelChangeThreadPriority(thid: i32, priority: i32) -> i32;
                }
                let thid = sceKernelGetThreadId();
                let _ = sceKernelChangeThreadCpuAffinityMask(thid, 0x0004_0000);
                let _ = sceKernelChangeThreadPriority(thid, 134);
            }
            for source in ["vmrp", "gddhy", "flymrp"] {
                let already = {
                    let guard = STORE_MEMORY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                    guard.as_ref().is_some_and(|m| m.contains_key(source))
                };
                if !already {
                    let _ = load_source_from_disk_or_bundle(source);
                }
            }
        });
}

pub fn get_or_fetch_source_items(source: &str) -> Result<Arc<Vec<StoreItem>>, String> {
    {
        let guard = STORE_MEMORY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cache) = guard.as_ref() {
            if let Some(items) = cache.get(source) {
                return Ok(Arc::clone(items));
            }
        }
    }

    if let Some(arc) = load_source_from_disk_or_bundle(source) {
        return Ok(arc);
    }

    let cache_file = cache_path_for(source);

    let items = match source {
        "gddhy" => {
            let mirrors = [
                "https://mrpstore.gddhy.net/api/list.json.gz",
                "http://mrpstore.gddhy.net/api/list.json.gz",
            ];
            let bytes = match http_get_with_fallback(&mirrors) {
                Ok(b) => b,
                Err(err) => {
                    let bundled_paths = [
                        "app0:gddhy_list.json.gz",
                        "app0:/gddhy_list.json.gz",
                        "data/gddhy_list.json.gz",
                        "mrp-vita/data/gddhy_list.json.gz",
                    ];
                    let mut found = None;
                    for p in bundled_paths {
                        if let Ok(b) = std::fs::read(p) {
                            found = Some(b);
                            break;
                        }
                    }
                    if let Some(b) = found {
                        b
                    } else {
                        return Err(err);
                    }
                }
            };
            let decomp = decompress_gzip_if_needed(&bytes)?;
            parse_gddhy(&decomp)?
        }
        "vmrp" => {
            let mirrors = [
                "https://fastly.jsdelivr.net/gh/vmrp/vmrp.github.io/public/data.txt",
                "https://gcore.jsdelivr.net/gh/vmrp/vmrp.github.io/public/data.txt",
                "https://gh-proxy.com/https://raw.githubusercontent.com/vmrp/vmrp.github.io/master/public/data.txt",
                "https://vmrp.github.io/public/data.txt",
            ];
            let bytes = match http_get_with_fallback(&mirrors) {
                Ok(b) => b,
                Err(err) => {
                    let bundled_paths = [
                        "app0:vmrp_data.txt.gz",
                        "app0:/vmrp_data.txt.gz",
                        "data/vmrp_data.txt.gz",
                        "mrp-vita/data/vmrp_data.txt.gz",
                    ];
                    let mut found = None;
                    for p in bundled_paths {
                        if let Ok(b) = std::fs::read(p) {
                            if let Ok(decomp) = decompress_gzip_if_needed(&b) {
                                found = Some(decomp);
                                break;
                            }
                        }
                    }
                    if let Some(b) = found {
                        b
                    } else {
                        return Err(err);
                    }
                }
            };
            parse_vmrp(&bytes)?
        }
        "flymrp" => {
            let mirrors = [
                "http://flymrp.zixing.fun/blob/api/list.json.gz",
                "https://flymrp.zixing.fun/blob/api/list.json.gz",
            ];
            let bytes = match http_get_with_fallback(&mirrors) {
                Ok(b) => b,
                Err(err) => {
                    let bundled_paths = [
                        "app0:flymrp_list.json.gz",
                        "app0:/flymrp_list.json.gz",
                        "data/flymrp_list.json.gz",
                        "mrp-vita/data/flymrp_list.json.gz",
                    ];
                    let mut found = None;
                    for p in bundled_paths {
                        if let Ok(b) = std::fs::read(p) {
                            found = Some(b);
                            break;
                        }
                    }
                    if let Some(b) = found {
                        b
                    } else {
                        return Err(err);
                    }
                }
            };
            let decomp = decompress_gzip_if_needed(&bytes)?;
            parse_flymrp(&decomp)?
        }
        _ => return Err(format!("unknown store source: {source}")),
    };

    let arc = Arc::new(items);
    {
        let mut guard = STORE_MEMORY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        map.insert(source.to_string(), Arc::clone(&arc));
    }
    write_cache_file_async(cache_file, Arc::clone(&arc));

    Ok(arc)
}

pub fn query_store(source: &str, search: &str, page: usize, page_size: usize) -> Result<StoreQueryResult, String> {
    let all_items = get_or_fetch_source_items(source)?;
    let search_clean = search.trim().to_lowercase();
    let page_size = if page_size == 0 { 7 } else { page_size.min(1000) };

    let (total, total_pages, page, items) = if search_clean.is_empty() {
        // Zero-copy slice directly from Arc<Vec<StoreItem>>: only clones the visible page (8 items).
        let total = all_items.len();
        let total_pages = if total == 0 { 1 } else { total.saturating_add(page_size - 1) / page_size };
        let page = page.max(1).min(total_pages);
        let start = page.saturating_sub(1).saturating_mul(page_size);
        let end = start.saturating_add(page_size).min(total);
        let items = if start < total {
            all_items[start..end].to_vec()
        } else {
            Vec::new()
        };
        (total, total_pages, page, items)
    } else {
        let filtered: Vec<&StoreItem> = all_items.iter().filter(|item| {
            item.title.to_lowercase().contains(&search_clean)
                || item.vendor.to_lowercase().contains(&search_clean)
                || item.filename.to_lowercase().contains(&search_clean)
                || item.description.to_lowercase().contains(&search_clean)
        }).collect();
        let total = filtered.len();
        let total_pages = if total == 0 { 1 } else { total.saturating_add(page_size - 1) / page_size };
        let page = page.max(1).min(total_pages);
        let start = page.saturating_sub(1).saturating_mul(page_size);
        let end = start.saturating_add(page_size).min(total);
        let items = if start < total {
            filtered[start..end].iter().map(|it| (*it).clone()).collect()
        } else {
            Vec::new()
        };
        (total, total_pages, page, items)
    };

    Ok(StoreQueryResult {
        source: source.to_string(),
        items,
        total,
        page,
        page_size,
        total_pages,
    })
}

pub fn download_mrp_file(url: &str, dest_dir: &Path, filename: &str) -> Result<PathBuf, String> {
    let clean_name = filename
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("game.mrp");
    if clean_name.is_empty() || clean_name == "." || clean_name == ".." {
        return Err("invalid destination filename".into());
    }
    let safe_name = if clean_name.ends_with(".mrp") || clean_name.ends_with(".MRP") {
        clean_name.to_string()
    } else {
        format!("{clean_name}.mrp")
    };
    let dest_path = dest_dir.join(&safe_name);
    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let temp_path = dest_dir.join(format!("{safe_name}.part"));

    // Stream download directly to `<safe_name>.part` (64 KiB stdio buffer, zero multi-MiB RAM peak).
    let mirrors: Vec<String> = if url.contains("vmrp.github.io/public/mrps/") {
        let file = url.split("vmrp.github.io/public/mrps/").nth(1).unwrap_or(filename);
        vec![
            format!("https://fastly.jsdelivr.net/gh/vmrp/vmrp.github.io/public/mrps/{file}"),
            format!("https://gcore.jsdelivr.net/gh/vmrp/vmrp.github.io/public/mrps/{file}"),
            format!("https://gh-proxy.com/https://raw.githubusercontent.com/vmrp/vmrp.github.io/master/public/mrps/{file}"),
            url.to_string(),
        ]
    } else {
        let mut mirrors = vec![url.to_string()];
        if url.starts_with("https://mrpstore.gddhy.net") {
            mirrors.push(url.replace("https://mrpstore.gddhy.net", "https://flymrp.zixing.fun/blob"));
        } else if url.starts_with("http://mrpstore.gddhy.net") {
            mirrors.push(url.replace("http://mrpstore.gddhy.net", "https://flymrp.zixing.fun/blob"));
        } else if url.starts_with("http://flymrp.zixing.fun/blob") {
            mirrors.push(url.replace("http://flymrp.zixing.fun/blob", "https://mrpstore.gddhy.net"));
        }
        if url.starts_with("http://") && !url.contains(":80/") {
            mirrors.push(url.replacen("http://", "https://", 1));
        }
        mirrors
    };
    let mirror_refs: Vec<&str> = mirrors.iter().map(|s| s.as_str()).collect();
    http_download_with_fallback(&mirror_refs, &temp_path)?;
    validate_downloaded_mrp_part(&temp_path)?;
    std::fs::rename(&temp_path, &dest_path).map_err(|e| {
        let _ = std::fs::remove_file(&temp_path);
        format!("failed to commit downloaded file: {e}")
    })?;
    Ok(dest_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bundled_gddhy_catalog_count() {
        let bytes = std::fs::read("data/gddhy_list.json.gz").expect("bundled gddhy file");
        let decomp = decompress_gzip_if_needed(&bytes).expect("decompression");
        let items = parse_gddhy(&decomp).expect("parse");
        assert_eq!(items.len(), 2648, "gddhy catalog must have exactly 2648 items");
    }

    #[test]
    fn test_bundled_flymrp_catalog_count() {
        let bytes = std::fs::read("data/flymrp_list.json.gz").expect("bundled flymrp file");
        let decomp = decompress_gzip_if_needed(&bytes).expect("decompression");
        let items = parse_flymrp(&decomp).expect("parse");
        assert_eq!(items.len(), 2640, "flymrp catalog must have exactly 2640 items");
    }

    #[test]
    fn test_bundled_vmrp_catalog_count() {
        let bytes = std::fs::read("data/vmrp_data.txt.gz").expect("bundled vmrp file");
        let decomp = decompress_gzip_if_needed(&bytes).expect("decompression");
        let items = parse_vmrp(&decomp).expect("parse");
        assert_eq!(items.len(), 664, "vmrp catalog must have exactly 664 items");
    }

    #[test]
    fn validate_downloaded_mrp_part_accepts_valid_and_cleans_up_invalid() {
        let dir = std::env::temp_dir().join(format!("mrp-store-part-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let bad = dir.join("html.mrp.part");
        std::fs::write(&bad, b"<html>404 Not Found</html>").unwrap();
        assert!(validate_downloaded_mrp_part(&bad).is_err());
        assert!(!bad.exists(), "invalid .part file must be removed");

        let tiny = dir.join("tiny.mrp.part");
        std::fs::write(&tiny, b"MRPG1234").unwrap();
        assert!(validate_downloaded_mrp_part(&tiny).is_err());
        assert!(!tiny.exists(), "truncated .part file must be removed");

        let ok = dir.join("valid.mrp.part");
        std::fs::write(&ok, b"MRPG0123456789abcdef").unwrap();
        assert_eq!(validate_downloaded_mrp_part(&ok).unwrap(), 20);
        assert!(ok.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
