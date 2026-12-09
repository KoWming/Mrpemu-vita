//! MopO (冒泡社区) ESB 0xA115 authentication codec, online MRP catalog metadata,
//! `ipaddr.ini` server configuration, and `gwyaz.mrp` / `gwysns.mrp` launcher bridge.
//!
//! No `.mrp` binaries or proprietary assets are bundled here; users supply their
//! own `gwyaz.mrp` and game `.mrp` packages under `ux0:data/Mrpemu/mythroad/`.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
#[cfg(feature = "skymrp")]
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(feature = "skymrp")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "skymrp")]
use std::sync::Mutex;

#[cfg(feature = "skymrp")]
use skymrp::{EsbSendPacket, StartMrpDepend, StartMrpParam};

pub const EXT_ID_REGLOGIN: i32 = 1280; // 0x0500
pub const SMOD_ID_LOGIN_MODID: u16 = 48816; // 0xBEB0
pub const ESB_FLAG_LOGIN: u16 = 38; // PACKET_ATTACH_UA(32) | PACKET_ATTACH_SESSION(2) | 4
pub const ESB_FLAG_LOGOUT: u16 = 32; // PACKET_ATTACH_UA(32)
pub const MSGCODE_LOGIN_PASSPORT_REQ: u16 = 0xA115; // 41237 (-24299i16)
pub const MSGCODE_LOGIN_LOGOUT_REQ: u16 = 0xA013; // 40979 (-24557i16)
pub const MSGCODE_LOGIN_LOGIN_RSP: u16 = 0xA012; // -24558i16
pub const MSGCODE_LOGIN_PASSPORT_RSP: u16 = 0xA116; // -24298i16
pub const LOGIN_TOKEN_REQ_VERSION: u32 = 1000;

pub const VM_EVENT_START_MRP: i32 = 2000;
pub const VM_EVENT_ESB: i32 = 2010;

pub const ESB_SUB_CONNECT: i32 = 0;
pub const ESB_SUB_SEND: i32 = 1;
pub const ESB_SUB_REGISTER: i32 = 2;
pub const ESB_SUB_UNREGISTER: i32 = 3;
pub const ESB_SUB_RETURN_UI: i32 = 4;
pub const ESB_SUB_REBOOT_MAINEXT: i32 = 5;

pub const MAINEXT_STATE_STARTED: u8 = 0;
pub const MAINEXT_STATE_WILL_REBOOT: u8 = 1;
pub const MAINEXT_STATE_JVM_WILL_REBOOT: u8 = 2;
pub const ESB_STATE_CONNECTED: u8 = 4;
const MOPO_AUTH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(25);

pub const MOPO_HTTP_LOGIN_URL: &str = "http://sns.elevensky.net:9999/snseap/snslogin";
pub const MOPO_HTTP_LOGIN_FALLBACK_IP_URL: &str = "http://106.14.191.196:9999/snseap/snslogin";
pub const MOPO_GET_MRP_URL: &str = "http://sns.elevensky.net:9999/snsmis/getmrpurl";
pub const MOPO_GET_MRP_FALLBACK_IP_URL: &str = "http://106.14.191.196:9999/snsmis/getmrpurl";
pub const MOPO_HOME_MIX_URL: &str = "http://sns.imopo.net/nsns-server/home/mix?skyid=0";
pub const MOPO_HTTP_LOGIN_HOST: &str = "sns.elevensky.net:9999";
pub const MOPO_OFFICIAL_ESB_HOST: &str = "sns.elevensky.net";
pub const MOPO_OFFICIAL_ESB_FALLBACK_IP: &str = "106.14.191.196";
pub const MOPO_OFFICIAL_ESB_PORT: u16 = 20100;
const MOPO_RES_MIGRATION_VERSION: u32 = 2;
pub const MOPO_CONFIG_VERSION: u32 = 4;

pub fn uses_http_login_endpoint(esb_server: &str) -> bool {
    let trimmed = esb_server.trim();
    trimmed.is_empty() || trimmed.starts_with("http://")
}

// --- 1. ESB 0xA115 / 0xA013 / 0xA116 / 0xA012 Protocol Codec ---

/// Encode a UTF-8 string into UTF-16BE bytes.
pub fn encode_utf16be(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

/// Decode UTF-16BE bytes into a Rust UTF-8 `String`.
pub fn decode_utf16be(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_be_bytes([chunk[0], chunk[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// Encode password bytes matching `PioHelper.getEncryptedBytesA` -> `EncryptUtil.getpasswd`:
/// `[0x00] || UTF-16BE(password)`.
pub fn encode_password_pio(password: &str) -> Vec<u8> {
    let pwd_be = encode_utf16be(password);
    let mut out = Vec::with_capacity(1 + pwd_be.len());
    out.push(0x00);
    out.extend_from_slice(&pwd_be);
    out
}

/// Build the Big-Endian `LoginAccountRequest` (ESB `0xA115`) packet matching
/// `BaseRequest` + `LoginAccountRequest` + `AccessEncContextFactory`.
pub fn encode_login_request(account: &str, password: &str) -> Result<Vec<u8>, String> {
    let account = account.trim();
    if account.is_empty() {
        return Err("账号不能为空".to_owned());
    }
    if password.is_empty() {
        return Err("密码不能为空".to_owned());
    }
    let account_bytes = encode_utf16be(account);
    if account_bytes.len() > u8::MAX as usize {
        return Err("账号长度超出协议上限".to_owned());
    }
    let password_bytes = encode_password_pio(password);
    if password_bytes.len() > u8::MAX as usize {
        return Err("密码长度超出协议上限".to_owned());
    }

    // BaseRequest header (8B): clientModuleId(2) + serverModuleId(2) + messageSize(2) + flag(2)
    // Body: messageCode(2) + loginTokenReqVersion(4) + nameLen(1) + name + pwdLen(1) + pwd
    let total_len = 8 + 2 + 4 + 1 + account_bytes.len() + 1 + password_bytes.len();
    if total_len > u16::MAX as usize {
        return Err("登录请求数据包过大".to_owned());
    }

    let mut buf = Vec::with_capacity(total_len);
    buf.extend_from_slice(&(EXT_ID_REGLOGIN as u16).to_be_bytes());
    buf.extend_from_slice(&SMOD_ID_LOGIN_MODID.to_be_bytes());
    buf.extend_from_slice(&(total_len as u16).to_be_bytes());
    buf.extend_from_slice(&ESB_FLAG_LOGIN.to_be_bytes());
    buf.extend_from_slice(&MSGCODE_LOGIN_PASSPORT_REQ.to_be_bytes());
    buf.extend_from_slice(&LOGIN_TOKEN_REQ_VERSION.to_be_bytes());
    buf.push(account_bytes.len() as u8);
    buf.extend_from_slice(&account_bytes);
    buf.push(password_bytes.len() as u8);
    buf.extend_from_slice(&password_bytes);
    Ok(buf)
}

/// Build the 10-byte Big-Endian `LoginOutRequest` (ESB `0xA013`) packet.
pub fn encode_logout_request() -> Vec<u8> {
    let mut buf = Vec::with_capacity(10);
    buf.extend_from_slice(&(EXT_ID_REGLOGIN as u16).to_be_bytes());
    buf.extend_from_slice(&SMOD_ID_LOGIN_MODID.to_be_bytes());
    buf.extend_from_slice(&10u16.to_be_bytes());
    buf.extend_from_slice(&ESB_FLAG_LOGOUT.to_be_bytes());
    buf.extend_from_slice(&MSGCODE_LOGIN_LOGOUT_REQ.to_be_bytes());
    buf
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MopoLoginResponse {
    pub response_code: u16,
    pub error_code: i8,
    pub error_message: Option<String>,
    pub sky_id: u32,
    pub account_name: String,
    pub nick_name: String,
    pub head_icon: u16,
    pub sex: u8,
    pub age: u8,
    pub province: String,
    pub token: Vec<u8>,
    pub encrypted_password: Vec<u8>,
}

pub fn format_login_error(code: i8, custom_msg: Option<&str>) -> String {
    if let Some(msg) = custom_msg {
        if !msg.trim().is_empty() {
            return msg.trim().to_owned();
        }
    }
    match code {
        0 => "登录成功".to_owned(),
        -1 => "账号不存在".to_owned(),
        -2 => "密码错误".to_owned(),
        -3 => "账号已被冻结".to_owned(),
        -4 => "账号名已存在".to_owned(),
        -5 => "昵称已存在".to_owned(),
        -8 => "账号已被锁定".to_owned(),
        -99 => "服务端拒绝登录".to_owned(),
        -100 => "ESB 消息发送失败".to_owned(),
        -101 => "账号已在其他设备登录".to_owned(),
        -102 => "ESB 连接状态异常".to_owned(),
        -103 => "无法连接 ESB 服务器".to_owned(),
        -104 => "登录超时，请检查网络或 ESB 服务器地址".to_owned(),
        1 => "服务器内部错误".to_owned(),
        other => format!("登录失败 (错误码 {other})"),
    }
}

/// Parse an inbound ESB payload dispatched to module `1280` (`EXT_ID_REGLOGIN`).
/// Returns `Ok(None)` if the packet is not a login response (`0xA012` / `0xA116`).
pub fn decode_login_response(data: &[u8]) -> Result<Option<MopoLoginResponse>, String> {
    if data.len() < 3 {
        return Ok(None);
    }
    let response_code = u16::from_be_bytes([data[0], data[1]]);
    if response_code != MSGCODE_LOGIN_LOGIN_RSP && response_code != MSGCODE_LOGIN_PASSPORT_RSP {
        return Ok(None);
    }
    let error_code = data[2] as i8;
    if error_code != 0 {
        let custom_msg = if error_code == -99 && data.len() >= 4 {
            let msg_len = data[3] as usize;
            let end = (4 + msg_len).min(data.len());
            Some(decode_utf16be(&data[4..end]))
        } else {
            None
        };
        let message = format_login_error(error_code, custom_msg.as_deref());
        return Ok(Some(MopoLoginResponse {
            response_code,
            error_code,
            error_message: Some(message),
            sky_id: 0,
            account_name: String::new(),
            nick_name: String::new(),
            head_icon: 0,
            sex: 0,
            age: 0,
            province: String::new(),
            token: Vec::new(),
            encrypted_password: Vec::new(),
        }));
    }

    let mut pos = 3usize;
    let take_u32 = |pos: &mut usize| -> Result<u32, String> {
        if *pos + 4 > data.len() {
            return Err("登录响应数据包截断(skyId)".to_owned());
        }
        let v = u32::from_be_bytes([data[*pos], data[*pos + 1], data[*pos + 2], data[*pos + 3]]);
        *pos += 4;
        Ok(v)
    };
    let take_u16 = |pos: &mut usize| -> Result<u16, String> {
        if *pos + 2 > data.len() {
            return Err("登录响应数据包截断(u16)".to_owned());
        }
        let v = u16::from_be_bytes([data[*pos], data[*pos + 1]]);
        *pos += 2;
        Ok(v)
    };
    let take_u8 = |pos: &mut usize| -> Result<u8, String> {
        if *pos + 1 > data.len() {
            return Err("登录响应数据包截断(u8)".to_owned());
        }
        let v = data[*pos];
        *pos += 1;
        Ok(v)
    };
    let take_len_prefixed = |pos: &mut usize| -> Result<Vec<u8>, String> {
        let len = take_u8(pos)? as usize;
        if *pos + len > data.len() {
            return Err("登录响应变长字段越界".to_owned());
        }
        let out = data[*pos..*pos + len].to_vec();
        *pos += len;
        Ok(out)
    };

    let sky_id = take_u32(&mut pos)?;
    let account_name = decode_utf16be(&take_len_prefixed(&mut pos)?);
    let nick_name = decode_utf16be(&take_len_prefixed(&mut pos)?);
    let head_icon = if pos + 2 <= data.len() { take_u16(&mut pos)? } else { 0 };
    let sex = if pos < data.len() { take_u8(&mut pos)? } else { 0 };
    let age = if pos < data.len() { take_u8(&mut pos)? } else { 0 };
    let province = if pos < data.len() {
        decode_utf16be(&take_len_prefixed(&mut pos).unwrap_or_default())
    } else {
        String::new()
    };
    let token = if pos < data.len() {
        take_len_prefixed(&mut pos).unwrap_or_default()
    } else {
        Vec::new()
    };
    // fixedLength 24 password field (optional if older server omits trailing fields)
    if pos + 24 <= data.len() {
        pos += 24;
    }
    let encrypted_password = if pos < data.len() {
        take_len_prefixed(&mut pos).unwrap_or_default()
    } else {
        Vec::new()
    };

    Ok(Some(MopoLoginResponse {
        response_code,
        error_code: 0,
        error_message: None,
        sky_id,
        account_name,
        nick_name,
        head_icon,
        sex,
        age,
        province,
        token,
        encrypted_password,
    }))
}

// --- 1b. MopO v9.108 Official Skymobi TLV HTTP Login (`/snseap/snslogin`) ---

fn push_tlv_bytes(buf: &mut Vec<u8>, tag: u32, val: &[u8]) {
    buf.extend_from_slice(&tag.to_be_bytes());
    buf.extend_from_slice(&(val.len() as u32).to_be_bytes());
    buf.extend_from_slice(val);
}

fn push_tlv_str(buf: &mut Vec<u8>, tag: u32, s: &str) {
    push_tlv_bytes(buf, tag, s.as_bytes());
}

fn push_tlv_i16(buf: &mut Vec<u8>, tag: u32, v: i16) {
    push_tlv_bytes(buf, tag, &v.to_be_bytes());
}

fn push_tlv_i32(buf: &mut Vec<u8>, tag: u32, v: i32) {
    push_tlv_bytes(buf, tag, &v.to_be_bytes());
}

/// Encode Skymobi TLV `LoginRequest` matching `冒泡社区 v9.108` (`HttpAccountLoginImpl.login`
/// -> `TLVBaseRequestEntity` + `BaseReq` + `LoginRequest`).
pub fn encode_http_tlv_login_request(
    account: &str,
    password: &str,
    screen_tag: &str,
) -> Result<Vec<u8>, String> {
    let account = account.trim();
    if account.is_empty() {
        return Err("账号不能为空".to_owned());
    }
    if password.is_empty() {
        return Err("密码不能为空".to_owned());
    }
    let pwd_pio = encode_password_pio(password);
    let screen = if screen_tag.trim().is_empty() {
        "240320"
    } else {
        screen_tag.trim()
    };

    let mut buf = Vec::with_capacity(320);
    // TLVBaseRequestEntity
    push_tlv_i16(&mut buf, 80, 35); // clientType = 35 (AppInfo.clientType)
    push_tlv_str(&mut buf, 83, "18_mopo_market_"); // channelNum
    push_tlv_str(
        &mut buf,
        100,
        "_864086040622841_460029707327302_com.skymobi.moposns",
    ); // sessionId
    push_tlv_i32(&mut buf, 2001, 9108); // moposnsVersion
    // BaseReq
    push_tlv_str(&mut buf, 50, "skymp"); // hsman (matches libmrpoid.so mr_getUserInfo manufactory)
    push_tlv_str(&mut buf, 51, "mopo"); // hstype (matches libmrpoid.so mr_getUserInfo type)
    push_tlv_str(&mut buf, 59, "460029707327302"); // imsi
    push_tlv_str(&mut buf, 60, "864086040622841"); // imei
    push_tlv_str(&mut buf, 85, screen); // screenSize
    push_tlv_str(&mut buf, 11_600_034, "mrpemu-vita-moposns-v9108"); // UUID
    // LoginRequest
    push_tlv_str(&mut buf, 11_010_003, account); // TLV_TAG_LINK_USRNAME
    push_tlv_bytes(&mut buf, 11_010_004, &pwd_pio); // TLV_TAG_LINK_ENCPWD
    push_tlv_str(&mut buf, 11_010_012, "1"); // source = SignRequest.getSignData
    Ok(buf)
}

/// Decode Skymobi TLV `LoginResponse` / `MopoError` from `/snseap/snslogin`.
pub fn decode_http_tlv_login_response(data: &[u8]) -> Result<MopoLoginResponse, String> {
    if data.len() < 8 {
        return Err("冒泡登录响应数据过短".to_owned());
    }
    let mut pos = 0usize;
    let mut resp_code: Option<i32> = None;
    let mut server_msg = String::new();
    let mut sky_id: u32 = 0;
    let mut token = Vec::new();
    let mut encrypted_password = Vec::new();
    let mut account_name = String::new();
    let mut nick_name = String::new();
    let mut head_icon: u16 = 0;
    let mut sex: u8 = 0;
    let mut province = String::new();

    while pos + 8 <= data.len() {
        let tag = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let len =
            u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
                as usize;
        pos += 8;
        if pos + len > data.len() {
            return Err("冒泡登录 TLV 响应字段长度越界".to_owned());
        }
        let val = &data[pos..pos + len];
        pos += len;

        match tag {
            1 if len == 4 => {
                resp_code = Some(i32::from_be_bytes([val[0], val[1], val[2], val[3]]));
            }
            2 => {
                server_msg = String::from_utf8_lossy(val)
                    .trim_matches('\0')
                    .trim()
                    .to_owned();
            }
            11_010_002 if len == 4 => {
                sky_id = u32::from_be_bytes([val[0], val[1], val[2], val[3]]);
            }
            11_010_014 => {
                token = val.to_vec();
            }
            11_010_004 => {
                encrypted_password = val.to_vec();
            }
            11_020_003 => {
                // Nested `LoginUserInfo` TLV sequence
                let mut upos = 0usize;
                while upos + 8 <= val.len() {
                    let utag = u32::from_be_bytes([
                        val[upos],
                        val[upos + 1],
                        val[upos + 2],
                        val[upos + 3],
                    ]);
                    let ulen = u32::from_be_bytes([
                        val[upos + 4],
                        val[upos + 5],
                        val[upos + 6],
                        val[upos + 7],
                    ]) as usize;
                    upos += 8;
                    if upos + ulen > val.len() {
                        break;
                    }
                    let uval = &val[upos..upos + ulen];
                    upos += ulen;
                    let as_utf8 = || {
                        String::from_utf8_lossy(uval)
                            .trim_matches('\0')
                            .trim()
                            .to_owned()
                    };
                    match utag {
                        11_010_003 => account_name = as_utf8(),
                        11_010_005 => nick_name = as_utf8(),
                        11_010_068 => {
                            head_icon = as_utf8().parse::<u16>().unwrap_or(0);
                        }
                        11_010_069 => {
                            sex = as_utf8().parse::<u8>().unwrap_or(1);
                        }
                        11_010_071 => province = as_utf8(),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let Some(code) = resp_code else {
        return Err("冒泡登录响应缺少状态码".to_owned());
    };

    if code == 2000 {
        let token_str = String::from_utf8_lossy(&token);
        if sky_id == 0 || sky_id == u32::MAX || token_str.trim_matches('\0').trim().is_empty() {
            return Ok(MopoLoginResponse {
                response_code: 2000,
                error_code: -99,
                error_message: Some("冒泡服务端返回空的登录令牌".to_owned()),
                sky_id: 0,
                account_name: String::new(),
                nick_name: String::new(),
                head_icon: 0,
                sex: 0,
                age: 0,
                province: String::new(),
                token: Vec::new(),
                encrypted_password: Vec::new(),
            });
        }
        return Ok(MopoLoginResponse {
            response_code: 2000,
            error_code: 0,
            error_message: None,
            sky_id,
            account_name,
            nick_name,
            head_icon,
            sex,
            age: 0,
            province,
            token,
            encrypted_password,
        });
    }

    let custom_msg = (!server_msg.is_empty()).then_some(server_msg.as_str());
    let (mapped_err, msg) = match code {
        110_102 => (-1i8, format_login_error(-1, custom_msg)),
        110_105 | 110_143 => (-2i8, format_login_error(-2, custom_msg)),
        110_128 => (-8i8, format_login_error(-8, custom_msg)),
        110_134 => (-3i8, format_login_error(-3, custom_msg)),
        _ => {
            let text = custom_msg
                .map(str::to_owned)
                .unwrap_or_else(|| format!("登录失败 (服务端错误码 {code})"));
            (-99i8, text)
        }
    };

    Ok(MopoLoginResponse {
        response_code: (code as u16),
        error_code: mapped_err,
        error_message: Some(msg),
        sky_id: 0,
        account_name: String::new(),
        nick_name: String::new(),
        head_icon: 0,
        sex: 0,
        age: 0,
        province: String::new(),
        token: Vec::new(),
        encrypted_password: Vec::new(),
    })
}

/// Authenticate against MopO v9.108's HTTP TLV endpoint (`http://sns.elevensky.net:9999/snseap/snslogin`,
/// or a user-supplied `http://...` override).
pub fn http_login_mopo(
    server_override: &str,
    account: &str,
    password: &str,
    screen_size: (u32, u32),
) -> Result<MopoLoginResponse, String> {
    let screen_tag = format!("{}{}", screen_size.0, screen_size.1);
    let req_body = encode_http_tlv_login_request(account, password, &screen_tag)?;
    let trimmed = server_override.trim();

    let rsp_bytes = if trimmed.starts_with("http://") {
        let url = if trimmed.contains("/snseap/") {
            trimmed.to_owned()
        } else {
            format!("{}/snseap/snslogin", trimmed.trim_end_matches('/'))
        };
        crate::store::http_post_binary(&url, "application/x-tar", None, &req_body)?
    } else {
        match crate::store::http_post_binary(
            MOPO_HTTP_LOGIN_URL,
            "application/x-tar",
            None,
            &req_body,
        ) {
            Ok(bytes) => bytes,
            Err(primary_err) => {
                crate::diagnostics::record(&format!(
                    "mopo: primary HTTP login host failed ({primary_err}), retrying fallback IP"
                ));
                crate::store::http_post_binary(
                    MOPO_HTTP_LOGIN_FALLBACK_IP_URL,
                    "application/x-tar",
                    Some(MOPO_HTTP_LOGIN_HOST),
                    &req_body,
                )
                .map_err(|_| primary_err)?
            }
        }
    };

    decode_http_tlv_login_response(&rsp_bytes)
}

// --- 1c. Official MopO MRP Direct Download URL Resolver (`/snsmis/getmrpurl`) ---

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MopoMrpUrlItem {
    pub mrp_name: String,
    pub version: u32,
    pub ext_id: u32,
    pub file_id: String,
    pub download_url: String,
}

/// Build Skymobi TLV request for `POST http://sns.elevensky.net:9999/snsmis/getmrpurl`
/// matching `com.skymobi.moposns.mrpmanager.c.a.b` in official `libMrpoid_V2034`.
pub fn encode_get_mrp_url_request(screen_tag: &str, items: &[(&str, u32)]) -> Vec<u8> {
    let screen = if screen_tag.trim().is_empty() {
        "240320"
    } else {
        screen_tag.trim()
    };
    let mut buf = Vec::with_capacity(160 + items.len() * 48);
    push_tlv_str(&mut buf, 100, "");
    push_tlv_str(&mut buf, 83, "100001");
    push_tlv_i16(&mut buf, 80, 1);
    push_tlv_str(&mut buf, 70_010_009, screen);
    push_tlv_str(&mut buf, 59, "460029707327302");
    push_tlv_str(&mut buf, 60, "864086040622841");
    push_tlv_str(&mut buf, 50, "skymp");
    push_tlv_str(&mut buf, 51, "mopo");
    for (mrp_name, version) in items {
        let mut sub = Vec::with_capacity(32 + mrp_name.len());
        push_tlv_str(&mut sub, 70_010_020, mrp_name);
        push_tlv_i32(&mut sub, 70_010_021, *version as i32);
        push_tlv_bytes(&mut buf, 70_020_003, &sub);
    }
    buf
}

/// Decode Skymobi TLV response from `/snsmis/getmrpurl` (`com.skymobi.moposns.mrpmanager.c.a.c`).
pub fn decode_get_mrp_url_response(data: &[u8]) -> Result<Vec<MopoMrpUrlItem>, String> {
    if data.len() < 8 {
        return Err("官方下载地址响应过短".to_owned());
    }
    let mut pos = 0usize;
    let mut resp_code: Option<i32> = None;
    let mut server_msg = String::new();
    let mut items = Vec::new();

    while pos + 8 <= data.len() {
        let tag = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let len =
            u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
                as usize;
        pos += 8;
        if pos + len > data.len() {
            return Err("官方下载地址响应字段越界".to_owned());
        }
        let val = &data[pos..pos + len];
        pos += len;

        match tag {
            1 if len == 4 => {
                resp_code = Some(i32::from_be_bytes([val[0], val[1], val[2], val[3]]));
            }
            2 => {
                server_msg = String::from_utf8_lossy(val)
                    .trim_matches('\0')
                    .trim()
                    .to_owned();
            }
            70_020_003 => {
                let mut sp = 0usize;
                let mut mrp_name = String::new();
                let mut version = 0u32;
                let mut ext_id = 0u32;
                let mut file_id = String::new();
                let mut download_url = String::new();
                while sp + 8 <= val.len() {
                    let st = u32::from_be_bytes([val[sp], val[sp + 1], val[sp + 2], val[sp + 3]]);
                    let sl = u32::from_be_bytes([
                        val[sp + 4],
                        val[sp + 5],
                        val[sp + 6],
                        val[sp + 7],
                    ]) as usize;
                    sp += 8;
                    if sp + sl > val.len() {
                        break;
                    }
                    let sv = &val[sp..sp + sl];
                    sp += sl;
                    let as_str = || {
                        String::from_utf8_lossy(sv)
                            .trim_matches('\0')
                            .trim()
                            .to_owned()
                    };
                    match st {
                        70_010_020 => mrp_name = as_str(),
                        70_010_021 if sl == 4 => {
                            version = u32::from_be_bytes([sv[0], sv[1], sv[2], sv[3]]);
                        }
                        70_010_022 if sl == 4 => {
                            ext_id = u32::from_be_bytes([sv[0], sv[1], sv[2], sv[3]]);
                        }
                        70_010_028 => file_id = as_str(),
                        70_010_029 => download_url = as_str(),
                        _ => {}
                    }
                }
                if !mrp_name.is_empty() && !download_url.is_empty() {
                    items.push(MopoMrpUrlItem {
                        mrp_name,
                        version,
                        ext_id,
                        file_id,
                        download_url,
                    });
                }
            }
            _ => {}
        }
    }

    match resp_code {
        Some(2000) => Ok(items),
        Some(code) => {
            if !server_msg.is_empty() {
                Err(server_msg)
            } else {
                Err(format!("获取官方下载地址失败 (错误码 {code})"))
            }
        }
        None => Err("官方下载地址响应缺少状态码".to_owned()),
    }
}

/// Query MopO's official `/snsmis/getmrpurl` service for FastDFS direct download URLs
/// (`http://dln.51mopo.com:80/mrpf/...`), returning a map of lowercased `mrpName -> url`.
pub fn fetch_mopo_mrp_urls(
    screen_tag: &str,
    items: &[(&str, u32)],
) -> Result<std::collections::HashMap<String, String>, String> {
    if items.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let req_body = encode_get_mrp_url_request(screen_tag, items);
    let rsp_bytes = match crate::store::http_post_binary(
        MOPO_GET_MRP_URL,
        "application/octet-stream",
        None,
        &req_body,
    ) {
        Ok(bytes) => bytes,
        Err(primary_err) => {
            crate::diagnostics::record(&format!(
                "mopo: getmrpurl primary host failed ({primary_err}), retrying fallback IP"
            ));
            crate::store::http_post_binary(
                MOPO_GET_MRP_FALLBACK_IP_URL,
                "application/octet-stream",
                Some(MOPO_HTTP_LOGIN_HOST),
                &req_body,
            )
            .map_err(|_| primary_err)?
        }
    };
    let parsed = decode_get_mrp_url_response(&rsp_bytes)?;
    let mut out = std::collections::HashMap::with_capacity(parsed.len());
    for item in parsed {
        out.insert(item.mrp_name.to_ascii_lowercase(), item.download_url);
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MopoDownloadFileSpec {
    pub mrp_name: String,
    pub version_240: u32,
    pub version_320: u32,
}

/// Build the exact list of `.mrp` files that need to be downloaded into `mythroad/gwy/`
/// for `spec`. When `force_redownload` is false, already-present files (and `font.mrp` /
/// `directpay.mrp` when `gwyaz.mrp` exists) are skipped.
pub fn plan_mopo_game_downloads(
    mythroad_dir: &Path,
    spec: &MopoGameSpec,
    force_redownload: bool,
) -> Vec<MopoDownloadFileSpec> {
    let has_gwyaz = find_gwyaz_path(mythroad_dir).is_some();
    let gwy_files = list_gwy_filenames_lower(mythroad_dir);
    let mut plan = Vec::new();
    let mut seen = HashSet::new();

    let mut push_if_needed = |name: &str, v240: u32, v320: u32, is_dep: bool| {
        let lower = name.to_ascii_lowercase();
        if lower.is_empty() || !seen.insert(lower.clone()) {
            return;
        }
        if is_dep
            && has_gwyaz
            && (lower == "font.mrp" || lower == "directpay.mrp")
        {
            return;
        }
        if !force_redownload && gwy_files.contains(&lower) {
            return;
        }
        plan.push(MopoDownloadFileSpec {
            mrp_name: name.to_owned(),
            version_240: v240,
            version_320: if v320 != 0 { v320 } else { v240 },
        });
    };

    push_if_needed(&spec.mrp_name, spec.version, spec.version_320x480, false);
    for d in &spec.depends {
        push_if_needed(&d.mrp_name, d.version, d.version, true);
    }
    plan
}

/// Resolve FastDFS download URLs for `plan` at `screen_size`, falling back to `240320`
/// for any module that MopO's server only hosts in 240x320.
pub fn resolve_mopo_download_urls(
    plan: &[MopoDownloadFileSpec],
    screen_size: (u32, u32),
) -> Result<(Vec<(String, String)>, bool), String> {
    if plan.is_empty() {
        return Ok((Vec::new(), false));
    }
    let primary_tag = format!("{}{}", screen_size.0, screen_size.1);
    let primary_req: Vec<(&str, u32)> = plan
        .iter()
        .map(|f| {
            let v = if primary_tag == "320480" {
                f.version_320
            } else {
                f.version_240
            };
            (f.mrp_name.as_str(), v)
        })
        .collect();
    let mut urls = fetch_mopo_mrp_urls(&primary_tag, &primary_req)?;

    let mut used_fallback_240 = false;
    if primary_tag != "240320" {
        let missing_for_primary: Vec<(&str, u32)> = plan
            .iter()
            .filter(|f| !urls.contains_key(&f.mrp_name.to_ascii_lowercase()))
            .map(|f| (f.mrp_name.as_str(), f.version_240))
            .collect();
        if !missing_for_primary.is_empty() {
            if let Ok(fb_urls) = fetch_mopo_mrp_urls("240320", &missing_for_primary) {
                if !fb_urls.is_empty() {
                    used_fallback_240 = true;
                    for (k, v) in fb_urls {
                        urls.entry(k).or_insert(v);
                    }
                }
            }
        }
    }

    let mut resolved = Vec::with_capacity(plan.len());
    let mut unresolved = Vec::new();
    for f in plan {
        if let Some(u) = urls.get(&f.mrp_name.to_ascii_lowercase()) {
            resolved.push((f.mrp_name.clone(), u.clone()));
        } else {
            unresolved.push(f.mrp_name.clone());
        }
    }
    if !unresolved.is_empty() {
        return Err(format!(
            "官方服务器未提供以下文件下载地址: {}",
            unresolved.join(", ")
        ));
    }
    Ok((resolved, used_fallback_240))
}

// --- 2. Built-in MopO Online Game Metadata Registry (Metadata Only, No ROMs) ---

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MopoDependSpec {
    pub mrp_name: String,
    pub ext_id: u16,
    #[serde(default)]
    pub version: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MopoGameSpec {
    pub title: String,
    pub mrp_name: String,
    pub ext_id: u16,
    pub entry_code: u32,
    pub arg: u32,
    pub arg1: u32,
    pub unload_flag: u8,
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub version_320x480: u32,
    pub depends: Vec<MopoDependSpec>,
}

/// Live progress snapshot of an in-flight or recently completed MopO MRP package download.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MopoDownloadSnapshot {
    pub active: bool,
    pub mrp_name: String,
    pub title: String,
    pub current_file: String,
    pub completed_files: usize,
    pub total_files: usize,
    pub resolution: String,
    pub message: String,
    pub error: Option<String>,
}

/// Status view of a MopO online game inspected against the local `mythroad` folder.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MopoGameEntry {
    pub title: String,
    pub mrp_name: String,
    pub ext_id: u16,
    pub entry_code: u32,
    pub has_main_mrp: bool,
    pub missing_depends: Vec<String>,
    pub ready: bool,
}

fn dep(mrp_name: &str, ext_id: u16, version: u32) -> MopoDependSpec {
    MopoDependSpec {
        mrp_name: mrp_name.to_owned(),
        ext_id,
        version,
    }
}

/// Exact 8 live MopO online MRP games published by official `冒泡社区.apk`
/// (`http://sns.imopo.net/nsns-server/home/mix` -> `msg.mrpGridVos`).
/// Retired titles whose game servers are offline are excluded from this list while still
/// kept in `MOPO_RETIRED_MODULE_NAMES` so they never leak into the single-player library.
pub fn builtin_mopo_games() -> Vec<MopoGameSpec> {
    vec![
        MopoGameSpec {
            title: "幻想三国".into(),
            mrp_name: "sanguo.mrp".into(),
            ext_id: 34048,
            entry_code: 99584,
            arg: 2,
            arg1: 0,
            unload_flag: 5,
            version: 34,
            version_320x480: 34,
            depends: vec![
                dep("font.mrp", 8704, 32),
                dep("cardcharge.mrp", 12544, 1001),
                dep("smscharge.mrp", 15616, 1204),
                dep("directpay.mrp", 15872, 1202),
                dep("smsbase.mrp", 59792, 1003),
            ],
        },
        MopoGameSpec {
            title: "战场女神".into(),
            mrp_name: "xaqd.mrp".into(),
            ext_id: 59616,
            entry_code: 125152,
            arg: 2,
            arg1: 0,
            unload_flag: 5,
            version: 67,
            version_320x480: 67,
            depends: vec![
                dep("font.mrp", 8704, 32),
                dep("directpay.mrp", 15872, 1202),
                dep("wm2pet.mrp", 52736, 67),
                dep("wm2.mrp", 52750, 67),
            ],
        },
        MopoGameSpec {
            title: "傲剑仙尊".into(),
            mrp_name: "zsol.mrp".into(),
            ext_id: 59178,
            entry_code: 124714,
            arg: 2,
            arg1: 0,
            unload_flag: 16,
            version: 40,
            version_320x480: 40,
            depends: vec![
                dep("font.mrp", 8704, 32),
                dep("directpay.mrp", 15872, 1202),
                dep("smscharge.mrp", 15616, 1204),
                dep("smsbase.mrp", 59792, 1003),
            ],
        },
        MopoGameSpec {
            title: "诛剑奇侠传".into(),
            mrp_name: "tlbb.mrp".into(),
            ext_id: 59392,
            entry_code: 124928,
            arg: 2,
            arg1: 0,
            unload_flag: 16,
            version: 11,
            version_320x480: 15,
            depends: vec![
                dep("font.mrp", 8704, 32),
                dep("directpay.mrp", 15872, 1202),
                dep("smscharge.mrp", 15616, 1204),
                dep("smsbase.mrp", 59792, 1003),
            ],
        },
        MopoGameSpec {
            title: "仙剑问情".into(),
            mrp_name: "wxjwq.mrp".into(),
            ext_id: 58816,
            entry_code: 124352,
            arg: 2,
            arg1: 0,
            unload_flag: 5,
            version: 1128,
            version_320x480: 1128,
            depends: vec![dep("font.mrp", 8704, 32), dep("directpay.mrp", 15872, 1202)],
        },
        MopoGameSpec {
            title: "主公快跑".into(),
            mrp_name: "yxlm.mrp".into(),
            ext_id: 59296,
            entry_code: 124832,
            arg: 2,
            arg1: 0,
            unload_flag: 5,
            version: 10,
            version_320x480: 10,
            depends: vec![dep("cardcharge.mrp", 12544, 1001), dep("font.mrp", 8704, 32)],
        },
        MopoGameSpec {
            title: "苍神劫".into(),
            mrp_name: "gcsjol.mrp".into(),
            ext_id: 59872,
            entry_code: 125408,
            arg: 2,
            arg1: 0,
            unload_flag: 1,
            version: 6,
            version_320x480: 6,
            depends: vec![dep("font.mrp", 8704, 32), dep("directpay.mrp", 15872, 1202)],
        },
        MopoGameSpec {
            title: "诛剑奇侠传".into(),
            mrp_name: "xlsbb.mrp".into(),
            ext_id: 59632,
            entry_code: 125168,
            arg: 2,
            arg1: 0,
            unload_flag: 16,
            version: 13,
            version_320x480: 13,
            depends: vec![
                dep("font.mrp", 8704, 32),
                dep("directpay.mrp", 15872, 1202),
                dep("smscharge.mrp", 15616, 1204),
                dep("smsbase.mrp", 59792, 1003),
            ],
        },
    ]
}

fn known_mopo_module_meta(mrp_name: &str) -> Option<(u16, u32, u32)> {
    match mrp_name.to_ascii_lowercase().as_str() {
        "sanguo.mrp" => Some((34048, 34, 34)),
        "xaqd.mrp" => Some((59616, 67, 67)),
        "zsol.mrp" => Some((59178, 40, 40)),
        "tlbb.mrp" => Some((59392, 11, 15)),
        "wxjwq.mrp" => Some((58816, 1128, 1128)),
        "yxlm.mrp" => Some((59296, 10, 10)),
        "gcsjol.mrp" => Some((59872, 6, 6)),
        "xlsbb.mrp" => Some((59632, 13, 13)),
        "font.mrp" => Some((8704, 32, 32)),
        "directpay.mrp" => Some((15872, 1202, 1202)),
        "smscharge.mrp" => Some((15616, 1204, 1204)),
        "smsbase.mrp" => Some((59792, 1003, 1003)),
        "cardcharge.mrp" => Some((12544, 1001, 1001)),
        "wm2pet.mrp" => Some((52736, 67, 67)),
        "wm2.mrp" => Some((52750, 67, 67)),
        _ => None,
    }
}

/// Parse official `http://sns.imopo.net/nsns-server/home/mix` JSON (`msg.mrpGridVos`) into
/// `MopoGameSpec` entries aligned with the live official MopO Android APK.
pub fn parse_official_home_mix_games(json_bytes: &[u8]) -> Result<Vec<MopoGameSpec>, String> {
    #[derive(Deserialize)]
    struct Root {
        #[serde(default)]
        msg: Option<Msg>,
    }
    #[derive(Deserialize)]
    struct Msg {
        #[serde(default, rename = "mrpGridVos")]
        mrp_grid_vos: Vec<GridVo>,
    }
    #[derive(Deserialize)]
    struct GridVo {
        #[serde(default)]
        title: String,
        #[serde(default)]
        parameters: String,
    }
    #[derive(Deserialize)]
    struct Params {
        #[serde(default)]
        mrp: String,
        #[serde(default)]
        ver: u32,
        #[serde(default)]
        enter: u32,
        #[serde(default)]
        arg: serde_json::Value,
        #[serde(default)]
        arg1: serde_json::Value,
        #[serde(default)]
        unload: u8,
        #[serde(default)]
        depend: String,
    }
    fn parse_u32_val(v: &serde_json::Value, default_val: u32) -> u32 {
        match v {
            serde_json::Value::Number(n) => n.as_u64().map(|x| x as u32).unwrap_or(default_val),
            serde_json::Value::String(s) => s.trim().parse::<u32>().unwrap_or(default_val),
            _ => default_val,
        }
    }

    let root: Root =
        serde_json::from_slice(json_bytes).map_err(|e| format!("解析官方游戏列表 JSON 失败: {e}"))?;
    let Some(msg) = root.msg else {
        return Err("官方游戏列表响应缺少 msg 字段".to_owned());
    };
    let builtin = builtin_mopo_games();
    let mut specs = Vec::with_capacity(msg.mrp_grid_vos.len());
    for vo in msg.mrp_grid_vos {
        let Ok(p) = serde_json::from_str::<Params>(&vo.parameters) else {
            continue;
        };
        let mrp_name = p.mrp.trim().to_owned();
        if mrp_name.is_empty() || p.enter == 0 {
            continue;
        }
        let known = builtin
            .iter()
            .find(|g| g.mrp_name.eq_ignore_ascii_case(&mrp_name));
        let (ext_id, v240, v320) = known_mopo_module_meta(&mrp_name).unwrap_or_else(|| {
            let derived_ext = p.enter.saturating_sub(65536) as u16;
            let ver = if p.ver != 0 { p.ver } else { 1 };
            (derived_ext, ver, ver)
        });
        let version = if p.ver != 0 { p.ver } else { v240 };
        let title = if !vo.title.trim().is_empty() {
            vo.title.trim().to_owned()
        } else if let Some(k) = known {
            k.title.clone()
        } else {
            mrp_name.clone()
        };
        let mut depends = Vec::new();
        for raw_dep in p.depend.split(',') {
            let dep_name = raw_dep.trim();
            if dep_name.is_empty() {
                continue;
            }
            if let Some((dep_ext, dep_v240, _)) = known_mopo_module_meta(dep_name) {
                depends.push(dep(dep_name, dep_ext, dep_v240));
            } else if let Some(kdep) = known.and_then(|k| {
                k.depends
                    .iter()
                    .find(|d| d.mrp_name.eq_ignore_ascii_case(dep_name))
            }) {
                depends.push(kdep.clone());
            } else {
                depends.push(dep(dep_name, 0, 0));
            }
        }
        specs.push(MopoGameSpec {
            title,
            mrp_name,
            ext_id,
            entry_code: p.enter,
            arg: parse_u32_val(&p.arg, 2),
            arg1: parse_u32_val(&p.arg1, 0),
            unload_flag: p.unload,
            version,
            version_320x480: if p.ver != 0 { p.ver } else { v320 },
            depends,
        });
    }
    if specs.is_empty() {
        return Err("官方游戏列表为空".to_owned());
    }
    Ok(specs)
}

pub fn official_mopo_cache_path(mythroad_dir: &Path) -> PathBuf {
    data_root_for(mythroad_dir).join("mopo_official_games.json")
}

/// Fetch live official MRP game catalog from `http://sns.imopo.net/nsns-server/home/mix?skyid=0`
/// and cache it atomically under `<data_root>/mopo_official_games.json`.
pub fn refresh_official_mopo_catalog(mythroad_dir: &Path) -> Result<Vec<MopoGameSpec>, String> {
    let raw = crate::store::http_get(MOPO_HOME_MIX_URL)?;
    let specs = parse_official_home_mix_games(&raw)?;
    let path = official_mopo_cache_path(mythroad_dir);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_vec_pretty(&specs) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, &json).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
    invalidate_mopo_disk_cache();
    Ok(specs)
}

fn data_root_for(mythroad_dir: &Path) -> PathBuf {
    if let Some(parent) = mythroad_dir.parent() {
        if parent != std::env::temp_dir() {
            return parent.to_path_buf();
        }
    }
    mythroad_dir.to_path_buf()
}

/// Merge built-in/cached official MopO game specs with optional user overrides in `mopo_games.json`.
pub fn load_mopo_game_specs(mythroad_dir: &Path) -> Vec<MopoGameSpec> {
    let mut specs = fs::read_to_string(official_mopo_cache_path(mythroad_dir))
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<MopoGameSpec>>(&raw).ok())
        .filter(|list| !list.is_empty())
        .unwrap_or_else(builtin_mopo_games);
    let custom_path = data_root_for(mythroad_dir).join("mopo_games.json");
    if let Ok(raw) = fs::read_to_string(&custom_path) {
        if let Ok(custom) = serde_json::from_str::<Vec<MopoGameSpec>>(&raw) {
            for item in custom {
                if let Some(existing) = specs
                    .iter_mut()
                    .find(|s| s.mrp_name.eq_ignore_ascii_case(&item.mrp_name))
                {
                    *existing = item;
                } else {
                    specs.push(item);
                }
            }
        }
    }
    specs
}

/// Core MopO launcher and runtime sub-modules bundled inside / extracted by `gwyaz.mrp`.
/// Excluded from the regular single-player Gallery/Library catalog even if placed in `mythroad/`.
pub const MOPO_CORE_MODULE_NAMES: &[&str] = &[
    "gwyaz.mrp",
    "gwysns.mrp",
    "directpay.mrp",
    "dload.mrp",
    "font.mrp",
    "gamehall.mrp",
    "gui.mrp",
    "pmsg.mrp",
    "reglogin.mrp",
    "resmng.mrp",
    "rollscr.mrp",
    "svrctrl.mrp",
    "vdload.mrp",
    "embfrd.mrp",
];

/// Retired MopO online titles and resources whose official servers are shut down.
/// Kept excluded from the single-player Gallery/Library catalog even if left in `mythroad/`.
pub const MOPO_RETIRED_MODULE_NAMES: &[&str] = &[
    "xyol.mrp",
    "gkdxy.mrp",
    "cwammo.mrp",
    "cwammores.mrp",
    "cwammores1.mrp",
    "ajss.mrp",
    "ssjx.mrp",
    "sgmj.mrp",
    "moli.mrp",
];

/// Dedicated directory for MopO online games and dependencies (`mythroad/gwy/`),
/// kept strictly separate from regular single-player games in `mythroad/`.
pub fn mopo_gwy_dir(mythroad_dir: &Path) -> PathBuf {
    mythroad_dir.join("gwy")
}

/// Lowercased `.mrp` filenames belonging to MopO (core launcher modules, built-in/custom
/// online games, retired online modules, and their dependencies) so the regular Gallery &
/// Library catalog excludes them.
pub fn mopo_excluded_catalog_names(mythroad_dir: &Path) -> HashSet<String> {
    let mut excluded = HashSet::with_capacity(64);
    for name in MOPO_CORE_MODULE_NAMES
        .iter()
        .chain(MOPO_RETIRED_MODULE_NAMES.iter())
    {
        excluded.insert((*name).to_owned());
    }
    for spec in load_mopo_game_specs(mythroad_dir) {
        if !spec.mrp_name.is_empty() {
            excluded.insert(spec.mrp_name.to_ascii_lowercase());
        }
        for dep in spec.depends {
            if !dep.mrp_name.is_empty() {
                excluded.insert(dep.mrp_name.to_ascii_lowercase());
            }
        }
    }
    excluded
}

pub fn is_mopo_excluded_catalog_name(mythroad_dir: &Path, file_name: &str) -> bool {
    mopo_excluded_catalog_names(mythroad_dir).contains(&file_name.to_ascii_lowercase())
}

/// Locate `gwyaz.mrp` inside `mythroad/gwy/` (preferred) or `mythroad/` (legacy fallback).
pub fn find_gwyaz_path(mythroad_dir: &Path) -> Option<PathBuf> {
    for rel in ["gwy/gwyaz.mrp", "gwyaz.mrp"] {
        let p = mythroad_dir.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Collect lowercased regular filenames present inside the isolated `mythroad/gwy/` directory.
fn list_gwy_filenames_lower(mythroad_dir: &Path) -> HashSet<String> {
    let mut names = HashSet::new();
    if let Ok(entries) = fs::read_dir(mopo_gwy_dir(mythroad_dir)) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if entry.path().is_file() {
                    names.insert(name.to_ascii_lowercase());
                }
            }
        }
    }
    names
}

/// Check whether a MopO online game or dependency `.mrp` exists in the isolated `mythroad/gwy/` directory.
/// Deliberately never scans `mythroad/` root so single-player library games never leak into MopO.
pub fn has_mopo_file(mythroad_dir: &Path, name: &str) -> bool {
    let exact = mopo_gwy_dir(mythroad_dir).join(name);
    if exact.is_file() {
        return true;
    }
    list_gwy_filenames_lower(mythroad_dir).contains(&name.to_ascii_lowercase())
}

/// Ensure the isolated `mythroad/gwy/` directory exists without copying files from the regular library.
pub fn stage_game_files_for_gwy(mythroad_dir: &Path, _spec: &MopoGameSpec) {
    let _ = fs::create_dir_all(mopo_gwy_dir(mythroad_dir));
}

/// List MopO games along with local file availability inside `mythroad/gwy/` (note `font.mrp`
/// & `directpay.mrp` are also bundled inside `gwyaz.mrp`, so they are satisfied when `gwyaz.mrp` exists).
pub fn inspect_mopo_games(mythroad_dir: &Path) -> Vec<MopoGameEntry> {
    let has_gwyaz = find_gwyaz_path(mythroad_dir).is_some();
    let gwy_files = list_gwy_filenames_lower(mythroad_dir);
    let specs = load_mopo_game_specs(mythroad_dir);
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let has_main = gwy_files.contains(&spec.mrp_name.to_ascii_lowercase());
        let mut missing = Vec::new();
        for d in &spec.depends {
            let bundled_in_gwyaz = has_gwyaz
                && (d.mrp_name.eq_ignore_ascii_case("font.mrp")
                    || d.mrp_name.eq_ignore_ascii_case("directpay.mrp"));
            if !bundled_in_gwyaz && !gwy_files.contains(&d.mrp_name.to_ascii_lowercase()) {
                missing.push(d.mrp_name.clone());
            }
        }
        let ready = has_gwyaz && has_main && missing.is_empty();
        out.push(MopoGameEntry {
            title: spec.title,
            mrp_name: spec.mrp_name,
            ext_id: spec.ext_id,
            entry_code: spec.entry_code,
            has_main_mrp: has_main,
            missing_depends: missing,
            ready,
        });
    }
    // Option A: keep full downloadable catalog, sorting ready games first, then missing-depends,
    // then downloadable games while preserving the classic official ordering inside each group.
    out.sort_by_key(|g| {
        if g.ready {
            0u8
        } else if g.has_main_mrp {
            1u8
        } else {
            2u8
        }
    });
    out
}

/// Normalize a MopO module filename to carry the `gwy/` prefix expected by
/// `gwysns.mrp` (`MrpInfoManager.defaultDir = "gwy/"`).
pub fn ensure_gwy_prefix(name: &str) -> String {
    let trimmed = name.trim().trim_start_matches(['/', '\\']);
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = trimmed.replace('\\', "/");
    if normalized.len() >= 4 && normalized[..4].eq_ignore_ascii_case("gwy/") {
        format!("gwy/{}", &normalized[4..])
    } else {
        format!("gwy/{normalized}")
    }
}

#[cfg(feature = "skymrp")]
pub fn spec_to_start_param(spec: &MopoGameSpec) -> StartMrpParam {
    StartMrpParam {
        node_type: 1,
        url: String::new(),
        ext_id: spec.ext_id,
        entry_code: spec.entry_code,
        arg: spec.arg,
        arg1: spec.arg1,
        unload_flag: spec.unload_flag,
        mrp_name: ensure_gwy_prefix(&spec.mrp_name),
        depends: spec
            .depends
            .iter()
            .map(|d| StartMrpDepend {
                mrp_name: ensure_gwy_prefix(&d.mrp_name),
                ext_id: d.ext_id,
            })
            .collect(),
    }
}

// --- 3. ESB Server (`ipaddr.ini`) & Persistent Account Config ---

fn write_ipaddr_targets(mythroad_dir: &Path, addr_port: &str) -> Result<(), String> {
    let root_ini = mythroad_dir.join("ipaddr.ini");
    fs::write(&root_ini, addr_port.as_bytes()).map_err(|e| format!("写入 ipaddr.ini 失败: {e}"))?;
    // Official `gwysns.mrp` (`readIpAddrFile`) always opens `ipaddr.ini` relative to the
    // Mythroad root (`mythroad/ipaddr.ini`), never `mythroad/gwy/ipaddr.ini`. Clean up any
    // legacy duplicate copy in `gwy/` so only the single active file remains.
    let legacy_gwy_ini = mythroad_dir.join("gwy").join("ipaddr.ini");
    if legacy_gwy_ini.is_file() {
        let _ = fs::remove_file(&legacy_gwy_ini);
    }
    Ok(())
}

fn extract_official_esb_host(esb_server: &str) -> Result<&str, String> {
    let trimmed = esb_server.trim();
    if let Some(rest) = trimmed.strip_prefix("http://") {
        let host_port = rest.split('/').next().unwrap_or("").trim();
        let host = host_port.split(':').next().unwrap_or("").trim();
        if host.is_empty() {
            return Err("HTTP 登录服务器地址无效 (示例: http://sns.elevensky.net:9999)".to_owned());
        }
        Ok(host)
    } else {
        Ok(MOPO_OFFICIAL_ESB_HOST)
    }
}

/// Validate and sync ESB server address into `mythroad/ipaddr.ini` (and `mythroad/gwy/ipaddr.ini`).
/// Custom `A.B.C.D:PORT` is written verbatim; empty string or `http://...` writes the official
/// MopO v9.108 ESB gateway `<ip>:20100` (`106.14.191.196:20100`, refreshed via DNS in background),
/// matching `com.skymobi.moposns.utils.Utils.initSnsLoginIp()` + `libmrpoid.so`.
pub fn sync_ipaddr_ini(mythroad_dir: &Path, esb_server: &str) -> Result<(), String> {
    let _ = prepare_runtime_ipaddr_ini(mythroad_dir, esb_server)?;
    Ok(())
}

/// Write `ipaddr.ini` immediately without blocking the UI thread on DNS, returning the
/// `IP:PORT` string written to disk.
pub fn prepare_runtime_ipaddr_ini(mythroad_dir: &Path, esb_server: &str) -> Result<String, String> {
    let trimmed = esb_server.trim();
    if uses_http_login_endpoint(trimmed) {
        let host = extract_official_esb_host(trimmed)?;
        let initial_ip = if host.parse::<std::net::Ipv4Addr>().is_ok() {
            host
        } else {
            MOPO_OFFICIAL_ESB_FALLBACK_IP
        };
        let content = format!("{initial_ip}:{MOPO_OFFICIAL_ESB_PORT}");
        write_ipaddr_targets(mythroad_dir, &content)?;
        return Ok(content);
    }
    // Validate IPv4:port format expected by `gwysns.mrp/cfunction.ext` (`readIpAddrFile,server:%d.%d.%d.%d:%d`)
    let Some((ip_part, port_part)) = trimmed.split_once(':') else {
        return Err("服务器格式应为 IP:端口 (自定义 ESB) 或留空使用官方服务器".to_owned());
    };
    let octets: Vec<&str> = ip_part.split('.').collect();
    if octets.len() != 4 || !octets.iter().all(|o| o.parse::<u8>().is_ok()) {
        return Err("ESB 服务器 IP 格式无效，需为 IPv4 地址".to_owned());
    }
    let port: u16 = port_part
        .parse()
        .map_err(|_| "ESB 服务器端口无效 (需为 1-65535)".to_owned())?;
    if port == 0 {
        return Err("ESB 服务器端口不能为 0".to_owned());
    }
    let content = format!("{ip_part}:{port}");
    write_ipaddr_targets(mythroad_dir, &content)?;
    Ok(content)
}

/// Resolve `sns.elevensky.net` (or custom `http://host`) on a background thread and refresh
/// `ipaddr.ini` if the resolved IPv4 differs from the initial fallback IP.
pub fn refresh_official_esb_ipaddr_ini(mythroad_dir: &Path, esb_server: &str) {
    use std::net::{SocketAddr, ToSocketAddrs};
    if !uses_http_login_endpoint(esb_server) {
        return;
    }
    let Ok(host) = extract_official_esb_host(esb_server) else {
        return;
    };
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return;
    }
    if let Ok(addrs) = (host, MOPO_OFFICIAL_ESB_PORT).to_socket_addrs() {
        for addr in addrs {
            if let SocketAddr::V4(v4) = addr {
                let ip = v4.ip().to_string();
                if ip != MOPO_OFFICIAL_ESB_FALLBACK_IP {
                    let content = format!("{ip}:{MOPO_OFFICIAL_ESB_PORT}");
                    let _ = write_ipaddr_targets(mythroad_dir, &content);
                    crate::diagnostics::record(&format!(
                        "mopo: refreshed official ESB gateway ipaddr.ini -> {content}"
                    ));
                }
                break;
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MopoAccountConfig {
    #[serde(default)]
    pub account: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub remember_password: bool,
    /// Optional custom ESB server `IP:PORT`; leave empty for default `mrc_freesky.51mrp.com`.
    #[serde(default)]
    pub esb_server: String,
    /// Guest screen size for MopO games (default `"240x320"`).
    #[serde(default = "default_mopo_resolution")]
    pub resolution: String,
    #[serde(default)]
    pub last_sky_id: u32,
    #[serde(default)]
    pub last_nick_name: String,
    /// Schema version (v2 = default 240x320; v3 = encrypted account/pwd; v4 = + encrypted lastSkyId/lastNickName).
    #[serde(default)]
    pub config_version: u32,
}

impl std::fmt::Debug for MopoAccountConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MopoAccountConfig")
            .field("account", &if self.account.is_empty() { "" } else { "<redacted>" })
            .field("password", &if self.password.is_empty() { "" } else { "<redacted>" })
            .field("remember_password", &self.remember_password)
            .field("esb_server", &self.esb_server)
            .field("resolution", &self.resolution)
            .field("last_sky_id", &if self.last_sky_id == 0 { "0" } else { "<redacted>" })
            .field(
                "last_nick_name",
                &if self.last_nick_name.is_empty() { "" } else { "<redacted>" },
            )
            .field("config_version", &self.config_version)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedMopoAccountConfig {
    #[serde(default)]
    account: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    remember_password: bool,
    #[serde(default)]
    esb_server: String,
    #[serde(default = "default_mopo_resolution")]
    resolution: String,
    #[serde(default)]
    last_sky_id: serde_json::Value,
    #[serde(default)]
    last_nick_name: String,
    #[serde(default)]
    config_version: u32,
}

fn default_mopo_resolution() -> String {
    "240x320".to_owned()
}

impl Default for MopoAccountConfig {
    fn default() -> Self {
        Self {
            account: String::new(),
            password: String::new(),
            remember_password: false,
            esb_server: String::new(),
            resolution: default_mopo_resolution(),
            last_sky_id: 0,
            last_nick_name: String::new(),
            config_version: MOPO_CONFIG_VERSION,
        }
    }
}

const MOPO_GAMES_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(10);

struct MopoDiskCache {
    dir: PathBuf,
    config: Option<MopoAccountConfig>,
    games: Option<Vec<MopoGameEntry>>,
    has_gwyaz: Option<bool>,
    games_refreshed_at: Option<std::time::Instant>,
}

static MOPO_DISK_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<MopoDiskCache>>> =
    std::sync::OnceLock::new();

fn mopo_disk_cache() -> &'static std::sync::Mutex<Option<MopoDiskCache>> {
    MOPO_DISK_CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

/// Drop cached MopO account/game inspection state so the next poll refreshes from `ux0:`.
pub fn invalidate_mopo_disk_cache() {
    if let Ok(mut guard) = mopo_disk_cache().lock() {
        *guard = None;
    }
}

/// Cached `load_mopo_config` for high-frequency UI status polls (`mopoGetStatus`),
/// avoiding synchronous `ux0:` flash reads every 300 ms on Core 0.
pub fn load_mopo_config_cached(mythroad_dir: &Path) -> MopoAccountConfig {
    if let Ok(guard) = mopo_disk_cache().lock() {
        if let Some(cache) = guard.as_ref() {
            if cache.dir == mythroad_dir {
                if let Some(ref cfg) = cache.config {
                    return cfg.clone();
                }
            }
        }
    }
    let cfg = load_mopo_config(mythroad_dir);
    if let Ok(mut guard) = mopo_disk_cache().lock() {
        let entry = guard.get_or_insert_with(|| MopoDiskCache {
            dir: mythroad_dir.to_path_buf(),
            config: None,
            games: None,
            has_gwyaz: None,
            games_refreshed_at: None,
        });
        if entry.dir != mythroad_dir {
            *entry = MopoDiskCache {
                dir: mythroad_dir.to_path_buf(),
                config: Some(cfg.clone()),
                games: None,
                has_gwyaz: None,
                games_refreshed_at: None,
            };
        } else {
            entry.config = Some(cfg.clone());
        }
    }
    cfg
}

fn ensure_mopo_games_cached(mythroad_dir: &Path) -> (Vec<MopoGameEntry>, bool) {
    if let Ok(guard) = mopo_disk_cache().lock() {
        if let Some(cache) = guard.as_ref() {
            if cache.dir == mythroad_dir
                && cache
                    .games_refreshed_at
                    .is_some_and(|t| t.elapsed() < MOPO_GAMES_CACHE_TTL)
            {
                if let (Some(ref games), Some(has_gwyaz)) = (&cache.games, cache.has_gwyaz) {
                    return (games.clone(), has_gwyaz);
                }
            }
        }
    }
    let has_gwyaz = find_gwyaz_path(mythroad_dir).is_some();
    let games = inspect_mopo_games(mythroad_dir);
    let now = std::time::Instant::now();
    if let Ok(mut guard) = mopo_disk_cache().lock() {
        let entry = guard.get_or_insert_with(|| MopoDiskCache {
            dir: mythroad_dir.to_path_buf(),
            config: None,
            games: None,
            has_gwyaz: None,
            games_refreshed_at: None,
        });
        if entry.dir != mythroad_dir {
            *entry = MopoDiskCache {
                dir: mythroad_dir.to_path_buf(),
                config: None,
                games: Some(games.clone()),
                has_gwyaz: Some(has_gwyaz),
                games_refreshed_at: Some(now),
            };
        } else {
            entry.games = Some(games.clone());
            entry.has_gwyaz = Some(has_gwyaz);
            entry.games_refreshed_at = Some(now);
        }
    }
    (games, has_gwyaz)
}

/// Cached `inspect_mopo_games` for 3 Hz lobby status polling.
pub fn inspect_mopo_games_cached(mythroad_dir: &Path) -> Vec<MopoGameEntry> {
    ensure_mopo_games_cached(mythroad_dir).0
}

/// Cached `find_gwyaz_path(...).is_some()` for 3 Hz lobby status polling.
pub fn find_gwyaz_cached(mythroad_dir: &Path) -> bool {
    ensure_mopo_games_cached(mythroad_dir).1
}

pub fn mopo_config_path(mythroad_dir: &Path) -> PathBuf {
    data_root_for(mythroad_dir).join("mopo_account.json")
}

pub fn load_mopo_config(mythroad_dir: &Path) -> MopoAccountConfig {
    let data_root = data_root_for(mythroad_dir);
    let path = data_root.join("mopo_account.json");
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(persisted) = serde_json::from_str::<PersistedMopoAccountConfig>(&raw) {
            let resolution = if persisted.config_version < MOPO_RES_MIGRATION_VERSION {
                default_mopo_resolution()
            } else {
                persisted.resolution
            };

            let acct_encrypted = crate::mopo_crypto::is_encrypted_value(&persisted.account);
            let pwd_encrypted = crate::mopo_crypto::is_encrypted_value(&persisted.password);
            let nick_encrypted = crate::mopo_crypto::is_encrypted_value(&persisted.last_nick_name);
            let sky_id_str = persisted.last_sky_id.as_str();
            let sky_id_encrypted = sky_id_str.is_some_and(crate::mopo_crypto::is_encrypted_value);

            let legacy_plain_sky_id = match &persisted.last_sky_id {
                serde_json::Value::Number(n) => {
                    n.as_u64().and_then(|v| u32::try_from(v).ok()).unwrap_or(0)
                }
                serde_json::Value::String(s) if !s.is_empty() && !sky_id_encrypted => {
                    s.trim().parse::<u32>().unwrap_or(0)
                }
                _ => 0,
            };

            let mut needs_encrypt_migration = (!persisted.account.is_empty() && !acct_encrypted)
                || (!persisted.password.is_empty() && !pwd_encrypted)
                || (!persisted.last_nick_name.is_empty() && !nick_encrypted)
                || legacy_plain_sky_id != 0;

            let mut master_key =
                if acct_encrypted || pwd_encrypted || nick_encrypted || sky_id_encrypted {
                    crate::mopo_crypto::load_existing_master_key(&data_root)
                } else {
                    None
                };

            let account = if acct_encrypted {
                match master_key.as_ref().and_then(|k| {
                    crate::mopo_crypto::decrypt_field(k, "account", &persisted.account).ok()
                }) {
                    Some(plain) => plain,
                    None => {
                        crate::diagnostics::record(
                            "mopo: stored account failed integrity verification; clearing",
                        );
                        String::new()
                    }
                }
            } else {
                persisted.account
            };

            let mut password = if pwd_encrypted {
                match master_key.as_ref().and_then(|k| {
                    crate::mopo_crypto::decrypt_field(k, "password", &persisted.password).ok()
                }) {
                    Some(plain) => plain,
                    None => {
                        crate::diagnostics::record(
                            "mopo: stored password failed integrity verification; clearing",
                        );
                        String::new()
                    }
                }
            } else {
                persisted.password
            };

            let last_sky_id = if let Some(enc) = sky_id_str.filter(|_| sky_id_encrypted) {
                match master_key
                    .as_ref()
                    .and_then(|k| crate::mopo_crypto::decrypt_field(k, "lastSkyId", enc).ok())
                    .and_then(|plain| plain.parse::<u32>().ok())
                {
                    Some(id) => id,
                    None => {
                        crate::diagnostics::record(
                            "mopo: stored lastSkyId failed integrity verification; clearing",
                        );
                        0
                    }
                }
            } else {
                legacy_plain_sky_id
            };

            let last_nick_name = if nick_encrypted {
                match master_key.as_ref().and_then(|k| {
                    crate::mopo_crypto::decrypt_field(k, "lastNickName", &persisted.last_nick_name)
                        .ok()
                }) {
                    Some(plain) => plain,
                    None => {
                        crate::diagnostics::record(
                            "mopo: stored lastNickName failed integrity verification; clearing",
                        );
                        String::new()
                    }
                }
            } else {
                persisted.last_nick_name
            };

            if let Some(ref mut k) = master_key {
                k.fill(0);
            }

            if !persisted.remember_password && !password.is_empty() {
                password.clear();
                needs_encrypt_migration = true;
            }

            let cfg = MopoAccountConfig {
                account,
                password,
                remember_password: persisted.remember_password,
                esb_server: persisted.esb_server,
                resolution,
                last_sky_id,
                last_nick_name,
                config_version: MOPO_CONFIG_VERSION,
            };

            // Automatically upgrade legacy plaintext fields in `mopo_account.json` to encrypted storage.
            if needs_encrypt_migration {
                let _ = save_mopo_config(mythroad_dir, &cfg);
            }
            return cfg;
        }
    }
    MopoAccountConfig::default()
}

pub fn save_mopo_config(mythroad_dir: &Path, cfg: &MopoAccountConfig) -> Result<(), String> {
    let mut cache_cfg = cfg.clone();
    cache_cfg.config_version = MOPO_CONFIG_VERSION;
    if !cache_cfg.remember_password {
        cache_cfg.password.clear();
    }

    let data_root = data_root_for(mythroad_dir);
    let path = data_root.join("mopo_account.json");
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let has_sensitive = !cache_cfg.account.is_empty()
        || !cache_cfg.password.is_empty()
        || cache_cfg.last_sky_id != 0
        || !cache_cfg.last_nick_name.is_empty();

    let (enc_account, enc_password, enc_sky_id, enc_nick) = if has_sensitive {
        let mut master_key = crate::mopo_crypto::load_or_create_master_key(&data_root)?;
        let acct = crate::mopo_crypto::encrypt_field(&master_key, "account", &cache_cfg.account);
        let pwd = crate::mopo_crypto::encrypt_field(&master_key, "password", &cache_cfg.password);
        let sky_id = if cache_cfg.last_sky_id != 0 {
            crate::mopo_crypto::encrypt_field(
                &master_key,
                "lastSkyId",
                &cache_cfg.last_sky_id.to_string(),
            )
        } else {
            String::new()
        };
        let nick = crate::mopo_crypto::encrypt_field(
            &master_key,
            "lastNickName",
            &cache_cfg.last_nick_name,
        );
        master_key.fill(0);
        (acct, pwd, sky_id, nick)
    } else {
        (String::new(), String::new(), String::new(), String::new())
    };

    let persisted = PersistedMopoAccountConfig {
        account: enc_account,
        password: enc_password,
        remember_password: cache_cfg.remember_password,
        esb_server: cache_cfg.esb_server.clone(),
        resolution: cache_cfg.resolution.clone(),
        last_sky_id: serde_json::Value::String(enc_sky_id),
        last_nick_name: enc_nick,
        config_version: MOPO_CONFIG_VERSION,
    };

    let json = serde_json::to_vec_pretty(&persisted).map_err(|e| e.to_string())?;
    crate::mopo_crypto::write_file_safely(&path, &json)
        .map_err(|e| format!("保存冒泡配置失败: {e}"))?;
    if let Ok(mut guard) = mopo_disk_cache().lock() {
        if let Some(cache) = guard.as_mut() {
            if cache.dir == mythroad_dir {
                cache.config = Some(cache_cfg);
            } else {
                *guard = None;
            }
        }
    }
    Ok(())
}

// --- 4. MopO Runtime Bridge State Machine ---

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MopoPhase {
    Idle,
    BootingMainExt,
    ConnectingEsb,
    LoggingIn,
    LoggedIn,
    LaunchingGame,
    InGame,
    DirectLogin,
    Error,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MopoStatusSnapshot {
    pub phase: MopoPhase,
    pub main_ext_ready: bool,
    pub esb_state: u8,
    pub esb_connected: bool,
    pub account: String,
    pub sky_id: u32,
    pub nick_name: String,
    pub esb_server: String,
    pub has_gwyaz: bool,
    pub active_game: Option<String>,
    pub error: Option<String>,
    pub games: Vec<MopoGameEntry>,
    #[serde(default)]
    pub download: Option<MopoDownloadSnapshot>,
}

#[cfg(feature = "skymrp")]
struct MopoBridgeInner {
    phase: MopoPhase,
    direct_visible: bool,
    use_http_auth: bool,
    http_auth_done: bool,
    http_authenticated: bool,
    esb_login_sent: bool,
    esb_authenticated: bool,
    main_ext_ready: bool,
    initial_entry_return_seen: bool,
    main_ext_will_reboot: bool,
    main_ext_need_esb_reconnect: bool,
    auth_started_at: Option<std::time::Instant>,
    esb_reconnect_attempts: u8,
    last_esb_reconnect_at: Option<std::time::Instant>,
    esb_state: u8,
    account: String,
    password: String,
    sky_id: u32,
    nick_name: String,
    esb_server: String,
    next_seq_id: i32,
    pending_sends: VecDeque<EsbSendPacket>,
    pending_events: VecDeque<(i32, i32, i32)>,
    pending_game: Option<MopoGameSpec>,
    active_game: Option<MopoGameSpec>,
    all_specs: Vec<MopoGameSpec>,
    error: Option<String>,
    returned_to_lobby: bool,
}

#[cfg(feature = "skymrp")]
pub struct MopoBridge {
    inner: Mutex<MopoBridgeInner>,
    foreground_visible: AtomicBool,
}

#[cfg(feature = "skymrp")]
impl MopoBridge {
    pub fn new(
        account: String,
        password: String,
        esb_server: String,
        all_specs: Vec<MopoGameSpec>,
        direct_visible: bool,
        pending_game: Option<MopoGameSpec>,
    ) -> Self {
        let initial_phase = if direct_visible {
            MopoPhase::DirectLogin
        } else {
            MopoPhase::BootingMainExt
        };
        let use_http_auth = !direct_visible && uses_http_login_endpoint(&esb_server);
        Self {
            inner: Mutex::new(MopoBridgeInner {
                phase: initial_phase,
                direct_visible,
                use_http_auth,
                http_auth_done: !use_http_auth,
                http_authenticated: false,
                esb_login_sent: false,
                esb_authenticated: false,
                main_ext_ready: false,
                initial_entry_return_seen: false,
                main_ext_will_reboot: false,
                main_ext_need_esb_reconnect: false,
                auth_started_at: (!direct_visible).then(std::time::Instant::now),
                esb_reconnect_attempts: 0,
                last_esb_reconnect_at: None,
                esb_state: 0,
                account,
                password,
                sky_id: 0,
                nick_name: String::new(),
                esb_server,
                next_seq_id: 1,
                pending_sends: VecDeque::new(),
                pending_events: VecDeque::new(),
                pending_game,
                active_game: None,
                all_specs,
                error: None,
                returned_to_lobby: false,
            }),
            foreground_visible: AtomicBool::new(direct_visible),
        }
    }

    pub fn uses_http_login(&self) -> bool {
        self.inner
            .lock()
            .map(|st| st.use_http_auth)
            .unwrap_or(false)
    }

    pub fn auth_credentials(&self) -> Option<(String, String, String)> {
        let st = self.inner.lock().ok()?;
        Some((
            st.esb_server.clone(),
            st.account.clone(),
            st.password.clone(),
        ))
    }

    fn maybe_send_esb_login_locked(st: &mut MopoBridgeInner) {
        if st.direct_visible
            || st.esb_authenticated
            || st.esb_state != ESB_STATE_CONNECTED
            || (st.use_http_auth && !st.http_auth_done)
            || matches!(
                st.phase,
                MopoPhase::Error | MopoPhase::LaunchingGame | MopoPhase::InGame
            )
        {
            return;
        }
        // Official `AccountLoginImpl` sends `0xA115` once per login attempt; `gwysns.mrp` already
        // retains queued packets across transient TCP reconnects and emits `esbSendResult(false)`
        // if delivery genuinely fails. Never enqueue a duplicate `0xA115` on repeated
        // `esbStateChange(4)` ticks, or MopO servers reply with `-99` ("网络繁忙，请稍候再试").
        if st.esb_login_sent {
            return;
        }
        match encode_login_request(&st.account, &st.password) {
            Ok(packet) => {
                let seq = st.next_seq_id;
                st.next_seq_id = st.next_seq_id.wrapping_add(1).max(1);
                st.pending_sends.push_back(EsbSendPacket {
                    mod_id: EXT_ID_REGLOGIN,
                    seq_id: seq,
                    data: packet,
                });
                st.pending_events
                    .push_back((VM_EVENT_ESB, ESB_SUB_SEND, 0));
                st.esb_login_sent = true;
                st.phase = MopoPhase::LoggingIn;
                st.error = None;
            }
            Err(e) => {
                st.phase = MopoPhase::Error;
                st.error = Some(e);
                st.auth_started_at = None;
                st.pending_game = None;
            }
        }
    }

    fn maybe_complete_authenticated_locked(
        st: &mut MopoBridgeInner,
        foreground_visible: &AtomicBool,
    ) {
        if !st.esb_authenticated
            || !st.main_ext_ready
            || matches!(
                st.phase,
                MopoPhase::Error | MopoPhase::LaunchingGame | MopoPhase::InGame
            )
        {
            return;
        }
        st.error = None;
        st.auth_started_at = None;
        if st.pending_game.is_some() {
            // Wait until `gwyaz.mrp` (`gameList_init.c`) emits its startup `ReturnEntryUI(0)`
            // so `gamelist_init` is initialized and its first return does not clobber the sub-game.
            if st.initial_entry_return_seen {
                if let Some(game) = st.pending_game.take() {
                    st.active_game = Some(game);
                    st.phase = MopoPhase::LaunchingGame;
                    st.returned_to_lobby = false;
                    st.pending_events.push_back((VM_EVENT_START_MRP, 1, 0));
                    foreground_visible.store(true, Ordering::Release);
                }
            } else {
                st.phase = MopoPhase::LoggedIn;
            }
        } else {
            st.phase = MopoPhase::LoggedIn;
        }
    }

    /// Deliver result from MopO v9.108 Skymobi TLV HTTP login (`/snseap/snslogin`), then
    /// trigger `gwysns.mrp` ESB `0xA115` authentication on `sns.elevensky.net:20100`
    /// (matching `HttpAccountLoginImpl.onResultAccepted` -> `AccountLoginImpl.accountLogin`).
    pub fn on_http_login_result(&self, result: Result<MopoLoginResponse, String>) {
        let Ok(mut st) = self.inner.lock() else { return };
        if st.direct_visible
            || !st.use_http_auth
            || matches!(
                st.phase,
                MopoPhase::Error | MopoPhase::LaunchingGame | MopoPhase::InGame
            )
        {
            return;
        }
        match result {
            Ok(parsed) if parsed.error_code == 0 => {
                st.sky_id = parsed.sky_id;
                if !parsed.account_name.is_empty() {
                    st.account = parsed.account_name;
                }
                st.nick_name = if parsed.nick_name.is_empty() {
                    st.account.clone()
                } else {
                    parsed.nick_name
                };
                st.http_authenticated = true;
                st.http_auth_done = true;
                st.error = None;
                crate::diagnostics::record(&format!(
                    "mopo: HTTP login succeeded sky_id={} nick={} esb_state={}",
                    st.sky_id, st.nick_name, st.esb_state
                ));
                Self::maybe_send_esb_login_locked(&mut st);
            }
            Ok(parsed) => {
                let msg = parsed
                    .error_message
                    .unwrap_or_else(|| format_login_error(parsed.error_code, None));
                crate::diagnostics::record(&format!(
                    "mopo: HTTP login rejected code={} msg={msg}",
                    parsed.error_code
                ));
                st.phase = MopoPhase::Error;
                st.auth_started_at = None;
                st.error = Some(msg);
                st.pending_game = None;
                self.foreground_visible.store(false, Ordering::Release);
            }
            Err(err) => {
                // If HTTP port 9999 had a transient transport issue, still allow ESB 0xA115 on
                // port 20100 to attempt direct authentication before failing the login session.
                crate::diagnostics::record(&format!(
                    "mopo: HTTP pre-login transport error ({err}), falling back to ESB 0xA115"
                ));
                st.http_auth_done = true;
                Self::maybe_send_esb_login_locked(&mut st);
            }
        }
    }

    /// True when the Vita renderer should display the MRP framebuffer (in-game or direct gwyaz mode).
    pub fn is_foreground_visible(&self) -> bool {
        self.foreground_visible.load(Ordering::Acquire)
    }

    pub fn foreground_title(&self) -> String {
        let Ok(st) = self.inner.lock() else {
            return "冒泡社区".to_owned();
        };
        if let Some(ref game) = st.active_game {
            game.title.clone()
        } else if st.direct_visible {
            "冒泡社区 (内置登录)".to_owned()
        } else {
            "冒泡社区".to_owned()
        }
    }

    pub fn take_returned_to_lobby(&self) -> bool {
        let Ok(mut st) = self.inner.lock() else {
            return false;
        };
        let v = st.returned_to_lobby;
        st.returned_to_lobby = false;
        v
    }

    pub fn snapshot(&self, mythroad_dir: &Path) -> MopoStatusSnapshot {
        let (games, has_gwyaz) = ensure_mopo_games_cached(mythroad_dir);
        let Ok(mut st) = self.inner.lock() else {
            return MopoStatusSnapshot {
                phase: MopoPhase::Error,
                main_ext_ready: false,
                esb_state: 0,
                esb_connected: false,
                account: String::new(),
                sky_id: 0,
                nick_name: String::new(),
                esb_server: String::new(),
                has_gwyaz,
                active_game: None,
                error: Some("MopO 状态锁异常".to_owned()),
                games,
                download: None,
            };
        };
        if !st.direct_visible
            && matches!(
                st.phase,
                MopoPhase::BootingMainExt | MopoPhase::ConnectingEsb | MopoPhase::LoggingIn
            )
            && st
                .auth_started_at
                .is_some_and(|t0| t0.elapsed() >= MOPO_AUTH_TIMEOUT)
        {
            st.phase = MopoPhase::Error;
            st.error = Some(format_login_error(-104, None));
            st.auth_started_at = None;
            st.pending_game = None;
        }
        MopoStatusSnapshot {
            phase: st.phase,
            main_ext_ready: st.main_ext_ready,
            esb_state: st.esb_state,
            esb_connected: st.esb_state == ESB_STATE_CONNECTED,
            account: st.account.clone(),
            sky_id: st.sky_id,
            nick_name: st.nick_name.clone(),
            esb_server: st.esb_server.clone(),
            has_gwyaz,
            active_game: st.active_game.as_ref().map(|g| g.title.clone()),
            error: st.error.clone(),
            games,
            download: None,
        }
    }

    pub fn phase(&self) -> MopoPhase {
        self.inner.lock().map(|s| s.phase).unwrap_or(MopoPhase::Error)
    }

    pub fn logged_in_profile(&self) -> Option<(u32, String)> {
        let st = self.inner.lock().ok()?;
        if st.sky_id != 0 {
            Some((st.sky_id, st.nick_name.clone()))
        } else {
            None
        }
    }

    /// Pop the next host-initiated `mr_event(code, param0, param1)` for the VM thread.
    pub fn pop_event(&self) -> Option<(i32, i32, i32)> {
        self.inner.lock().ok()?.pending_events.pop_front()
    }

    /// Queue launching a MopO online game inside the currently authenticated `gwyaz.mrp` VM.
    /// Returns `Ok(true)` if the caller should immediately wake the worker with
    /// `Event::Custom { code: VM_EVENT_START_MRP, param0: 1, param1: 0 }`, or
    /// `Ok(false)` if login is still in progress and launch will fire automatically once logged in.
    pub fn prepare_launch_game(&self, spec: MopoGameSpec) -> Result<bool, String> {
        let mut st = self.inner.lock().map_err(|_| "MopO 状态锁异常".to_owned())?;
        if st.phase == MopoPhase::LoggedIn {
            if !st.initial_entry_return_seen {
                st.pending_game = Some(spec);
                return Ok(false);
            }
            st.active_game = Some(spec);
            st.phase = MopoPhase::LaunchingGame;
            st.error = None;
            st.returned_to_lobby = false;
            self.foreground_visible.store(true, Ordering::Release);
            Ok(true)
        } else if matches!(
            st.phase,
            MopoPhase::BootingMainExt | MopoPhase::ConnectingEsb | MopoPhase::LoggingIn
        ) {
            st.pending_game = Some(spec);
            Ok(false)
        } else {
            Err("请先登录冒泡社区账号".to_owned())
        }
    }

    /// Hide the foreground sub-game and return to the MopO lobby while keeping the ESB session alive.
    pub fn hide_foreground_to_lobby(&self) {
        if let Ok(mut st) = self.inner.lock() {
            if !st.direct_visible {
                st.active_game = None;
                if st.sky_id != 0 {
                    st.phase = MopoPhase::LoggedIn;
                }
            }
            self.foreground_visible.store(false, Ordering::Release);
        }
    }

    /// Queue launching a MopO online game and enqueue `(2000, 1, 0)` internally.
    pub fn request_launch_game(&self, spec: MopoGameSpec) -> Result<(), String> {
        if self.prepare_launch_game(spec)? {
            if let Ok(mut st) = self.inner.lock() {
                st.pending_events.push_back((VM_EVENT_START_MRP, 1, 0));
            }
        }
        Ok(())
    }

    /// Trigger ESB `0xA013` logout packet before tearing down the MopO worker.
    pub fn queue_logout(&self) {
        if let Ok(mut st) = self.inner.lock() {
            if st.esb_state == ESB_STATE_CONNECTED {
                let seq = st.next_seq_id;
                st.next_seq_id = st.next_seq_id.wrapping_add(1).max(1);
                st.pending_sends.push_back(EsbSendPacket {
                    mod_id: EXT_ID_REGLOGIN,
                    seq_id: seq,
                    data: encode_logout_request(),
                });
                st.pending_events
                    .push_back((VM_EVENT_ESB, ESB_SUB_SEND, 0));
            }
            self.foreground_visible.store(false, Ordering::Release);
        }
    }

    // --- Callbacks invoked synchronously from `WorkerHost` (`skymrp::Host`) ---

    pub fn on_main_ext_state_change(&self, state: u8) {
        crate::diagnostics::record(&format!("mopo: mainExtStateChange state={state}"));
        let Ok(mut st) = self.inner.lock() else { return };
        match state {
            MAINEXT_STATE_STARTED => {
                st.main_ext_ready = true;
                if st.direct_visible {
                    st.main_ext_will_reboot = false;
                    st.main_ext_need_esb_reconnect = false;
                    return;
                }
                if st.phase == MopoPhase::BootingMainExt {
                    st.main_ext_will_reboot = false;
                    st.main_ext_need_esb_reconnect = false;
                    st.phase = MopoPhase::ConnectingEsb;
                    // 1. Register EXT_ID_REGLOGIN (1280) with gwysns.mrp
                    st.pending_events
                        .push_back((VM_EVENT_ESB, ESB_SUB_REGISTER, EXT_ID_REGLOGIN));
                    // 2. Initiate ESB TCP connection (official 106.14.191.196:20100 or custom IP:PORT)
                    st.pending_events
                        .push_back((VM_EVENT_ESB, ESB_SUB_CONNECT, 0));
                } else if st.main_ext_will_reboot {
                    // Mirrors ESBEngineImpl.acttionByState(0): re-register modules after mainExt reboot,
                    // and reconnect ESB only when JVM reboot (`state == 2`) requested `_needReconnect`.
                    let need_reconnect = st.main_ext_need_esb_reconnect;
                    st.main_ext_will_reboot = false;
                    st.main_ext_need_esb_reconnect = false;
                    st.pending_events
                        .push_back((VM_EVENT_ESB, ESB_SUB_REGISTER, EXT_ID_REGLOGIN));
                    if need_reconnect
                        && matches!(
                            st.phase,
                            MopoPhase::ConnectingEsb | MopoPhase::LoggingIn | MopoPhase::LoggedIn
                        )
                    {
                        if !st.esb_authenticated && st.phase == MopoPhase::LoggingIn {
                            st.pending_sends.clear();
                            st.esb_login_sent = false;
                            st.phase = MopoPhase::ConnectingEsb;
                        }
                        st.pending_events
                            .push_back((VM_EVENT_ESB, ESB_SUB_CONNECT, 0));
                    }
                }
                Self::maybe_complete_authenticated_locked(&mut st, &self.foreground_visible);
            }
            MAINEXT_STATE_WILL_REBOOT => {
                st.main_ext_ready = false;
                st.main_ext_will_reboot = true;
                st.esb_state = 9;
            }
            MAINEXT_STATE_JVM_WILL_REBOOT => {
                st.main_ext_ready = false;
                st.main_ext_will_reboot = true;
                st.main_ext_need_esb_reconnect = true;
                st.esb_state = 9;
            }
            _ => {}
        }
    }

    pub fn on_esb_state_change(&self, state: u8) {
        crate::diagnostics::record(&format!("mopo: esbStateChange state={state}"));
        let Ok(mut st) = self.inner.lock() else { return };
        st.esb_state = state;
        if st.direct_visible {
            return;
        }
        match state {
            ESB_STATE_CONNECTED => {
                Self::maybe_send_esb_login_locked(&mut st);
            }
            2 | 8 => {
                // ESB connect failed
                if !st.main_ext_will_reboot
                    && matches!(
                        st.phase,
                        MopoPhase::ConnectingEsb | MopoPhase::LoggingIn
                    )
                {
                    st.phase = MopoPhase::Error;
                    st.error = Some(format_login_error(-103, None));
                    st.auth_started_at = None;
                    st.pending_game = None;
                }
            }
            5 | 6 | 7 | 9 | 10 => {
                // ESB connection dropped (ignore transient drop if mainExt is rebooting)
                if !st.main_ext_will_reboot {
                    if st.phase == MopoPhase::LoggingIn {
                        st.phase = MopoPhase::Error;
                        st.error = Some("ESB 连接已断开，请重试".to_owned());
                        st.auth_started_at = None;
                        st.pending_game = None;
                    } else if st.phase == MopoPhase::LoggedIn && st.main_ext_ready {
                        const MAX_ESB_AUTO_RECONNECTS: u8 = 3;
                        const RECONNECT_COOLDOWN: std::time::Duration =
                            std::time::Duration::from_secs(2);
                        let cooldown_ok = st
                            .last_esb_reconnect_at
                            .is_none_or(|t| t.elapsed() >= RECONNECT_COOLDOWN);
                        if st.esb_reconnect_attempts < MAX_ESB_AUTO_RECONNECTS && cooldown_ok {
                            st.esb_reconnect_attempts += 1;
                            st.last_esb_reconnect_at = Some(std::time::Instant::now());
                            st.esb_authenticated = false;
                            st.esb_login_sent = false;
                            st.pending_sends.clear();
                            st.phase = MopoPhase::ConnectingEsb;
                            st.auth_started_at = Some(std::time::Instant::now());
                            st.error = None;
                            st.pending_events.push_back((
                                VM_EVENT_ESB,
                                ESB_SUB_REGISTER,
                                EXT_ID_REGLOGIN,
                            ));
                            st.pending_events
                                .push_back((VM_EVENT_ESB, ESB_SUB_CONNECT, 0));
                            crate::diagnostics::record(&format!(
                                "mopo: ESB dropped in lobby (state={state}), auto-reconnecting ({}/{})",
                                st.esb_reconnect_attempts, MAX_ESB_AUTO_RECONNECTS
                            ));
                        } else if st.esb_reconnect_attempts >= MAX_ESB_AUTO_RECONNECTS {
                            st.phase = MopoPhase::Error;
                            st.error = Some("ESB 连接已断开，请重新登录".to_owned());
                            st.auth_started_at = None;
                            st.pending_game = None;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub fn take_esb_send_packet(&self) -> Option<EsbSendPacket> {
        let mut st = self.inner.lock().ok()?;
        let pkt = st.pending_sends.pop_front();
        if let Some(ref p) = pkt {
            crate::diagnostics::record(&format!(
                "mopo: delivering ESB send packet mod={} seq={} len={}",
                p.mod_id,
                p.seq_id,
                p.data.len()
            ));
        }
        pkt
    }

    pub fn on_esb_send_result(&self, mod_id: i32, success: bool, seq_id: i32) {
        crate::diagnostics::record(&format!(
            "mopo: esbSendResult mod={mod_id} success={success} seq={seq_id}"
        ));
        if !success {
            if let Ok(mut st) = self.inner.lock() {
                if st.phase == MopoPhase::LoggingIn {
                    st.phase = MopoPhase::Error;
                    st.error = Some(format_login_error(-100, None));
                }
            }
        }
    }

    pub fn on_esb_receive_message(&self, mod_id: i32, data: &[u8]) {
        crate::diagnostics::record(&format!(
            "mopo: esbReceiveMessage mod={mod_id} len={}",
            data.len()
        ));
        if mod_id != EXT_ID_REGLOGIN {
            return;
        }
        let parsed = match decode_login_response(data) {
            Ok(Some(rsp)) => rsp,
            Ok(None) => return,
            Err(err) => {
                if let Ok(mut st) = self.inner.lock() {
                    if st.phase == MopoPhase::LoggingIn {
                        st.phase = MopoPhase::Error;
                        st.error = Some(err);
                    }
                }
                return;
            }
        };

        let Ok(mut st) = self.inner.lock() else { return };
        if parsed.error_code == 0 {
            if parsed.sky_id != 0 {
                st.sky_id = parsed.sky_id;
            }
            if !parsed.account_name.is_empty() {
                st.account = parsed.account_name;
            }
            if !parsed.nick_name.is_empty() {
                st.nick_name = parsed.nick_name;
            } else if st.nick_name.is_empty() {
                st.nick_name = st.account.clone();
            }
            st.esb_authenticated = true;
            st.esb_reconnect_attempts = 0;
            st.error = None;
            if st.phase == MopoPhase::Error {
                // Recover cleanly if a transient `-99` rate-limit packet arrived just before
                // the real `0xA116` success response.
                st.phase = MopoPhase::LoggingIn;
            }
            crate::diagnostics::record(&format!(
                "mopo: ESB login succeeded sky_id={} nick={}",
                st.sky_id, st.nick_name
            ));
            Self::maybe_complete_authenticated_locked(&mut st, &self.foreground_visible);
        } else {
            if st.esb_authenticated {
                crate::diagnostics::record(&format!(
                    "mopo: ignoring trailing ESB login error code={} after auth succeeded",
                    parsed.error_code
                ));
                return;
            }
            st.phase = MopoPhase::Error;
            st.auth_started_at = None;
            st.error = parsed
                .error_message
                .or_else(|| Some(format_login_error(parsed.error_code, None)));
            st.pending_game = None;
            self.foreground_visible.store(false, Ordering::Release);
        }
    }

    pub fn get_start_mrp_param(&self, ext_id: i32) -> Option<StartMrpParam> {
        let mut st = self.inner.lock().ok()?;
        let spec = if ext_id > 0 {
            st.all_specs
                .iter()
                .find(|s| i32::from(s.ext_id) == ext_id)
                .cloned()
                .or_else(|| st.active_game.clone())
        } else {
            st.active_game.clone()
        }?;
        if st.phase == MopoPhase::LaunchingGame {
            st.phase = MopoPhase::InGame;
        }
        crate::diagnostics::record(&format!(
            "mopo: getStartMrpParam(ext_id={ext_id}) -> {} (ext={}, enter={})",
            spec.mrp_name, spec.ext_id, spec.entry_code
        ));
        Some(spec_to_start_param(&spec))
    }

    pub fn on_return_entry_ui(&self, code: i32) {
        crate::diagnostics::record(&format!("mopo: returnEntryUI code={code}"));
        if let Ok(mut st) = self.inner.lock() {
            // Mirrors EmulatorNativeAdapterImpl.N2J_ReturnEntryUI: send vm_event(2010, 4, 0),
            // and reboot mainExt (2010, 5, 0) only when code != 0.
            st.pending_events
                .push_back((VM_EVENT_ESB, ESB_SUB_RETURN_UI, 0));
            if code != 0 {
                st.pending_events
                    .push_back((VM_EVENT_ESB, ESB_SUB_REBOOT_MAINEXT, 0));
            }
            if !st.direct_visible {
                // On initial boot, `gwyaz.mrp` (`gameList_init.c`) routinely emits `ReturnEntryUI(0)`
                // (`MrpStartFlow.isFirstReturn == true`) to tell Android to hide the boot splash while
                // keeping background ESB connect/login alive. Only transition back to lobby when a
                // foreground sub-game was actually active or launching.
                let was_in_subgame = st.active_game.is_some()
                    || matches!(st.phase, MopoPhase::LaunchingGame | MopoPhase::InGame);
                if was_in_subgame {
                    st.active_game = None;
                    st.phase = if st.sky_id != 0 {
                        MopoPhase::LoggedIn
                    } else {
                        MopoPhase::Idle
                    };
                    st.returned_to_lobby = true;
                    self.foreground_visible.store(false, Ordering::Release);
                } else {
                    self.foreground_visible.store(false, Ordering::Release);
                    if !st.initial_entry_return_seen && code == 0 {
                        st.initial_entry_return_seen = true;
                        Self::maybe_complete_authenticated_locked(
                            &mut st,
                            &self.foreground_visible,
                        );
                    }
                }
            }
        }
    }

    pub fn on_start_mrp_error(&self) {
        crate::diagnostics::record("mopo: setStartMrpError");
        if let Ok(mut st) = self.inner.lock() {
            st.pending_events
                .push_back((VM_EVENT_ESB, ESB_SUB_RETURN_UI, 0));
            let game_title = st
                .active_game
                .as_ref()
                .map(|g| g.title.clone())
                .unwrap_or_else(|| "游戏".to_owned());
            st.active_game = None;
            st.error = Some(format!(
                "启动 {game_title} 失败，请确认游戏主包与依赖包已放入 mythroad/gwy/"
            ));
            st.phase = if st.sky_id != 0 {
                MopoPhase::LoggedIn
            } else {
                MopoPhase::Error
            };
            st.returned_to_lobby = true;
            self.foreground_visible.store(false, Ordering::Release);
        }
    }
}

/// Spawn background Skymobi TLV HTTP authentication + DNS refresh for `ipaddr.ini`
/// when `bridge.uses_http_login()` is active.
#[cfg(feature = "skymrp")]
pub fn spawn_http_login_task(
    bridge: std::sync::Arc<MopoBridge>,
    mythroad_dir: PathBuf,
    screen_size: (u32, u32),
) {
    if !bridge.uses_http_login() {
        return;
    }
    let Some((server_override, account, password)) = bridge.auth_credentials() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("mopo-http-auth".into())
        .spawn(move || {
            refresh_official_esb_ipaddr_ini(&mythroad_dir, &server_override);
            let res = http_login_mopo(&server_override, &account, &password, screen_size);
            bridge.on_http_login_result(res);
            if let Ok(specs) = refresh_official_mopo_catalog(&mythroad_dir) {
                crate::diagnostics::record(&format!(
                    "mopo: refreshed official home/mix catalog ({} games)",
                    specs.len()
                ));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pio_password_encodes_leading_zero_plus_utf16be() {
        let bytes = encode_password_pio("123456");
        assert_eq!(
            bytes,
            vec![0x00, 0x00, b'1', 0x00, b'2', 0x00, b'3', 0x00, b'4', 0x00, b'5', 0x00, b'6']
        );
    }

    #[test]
    fn login_request_wire_format_matches_esb_a115_spec() {
        let pkt = encode_login_request("ab", "12").unwrap();
        // Header (8B) + msgCode (2B) + ver (4B) + nameLen(1) + name(4) + pwdLen(1) + pwd(5) = 25B
        assert_eq!(pkt.len(), 25);
        assert_eq!(u16::from_be_bytes([pkt[0], pkt[1]]), 0x0500); // clientModuleId = 1280
        assert_eq!(u16::from_be_bytes([pkt[2], pkt[3]]), 0xBEB0); // serverModuleId = 48816
        assert_eq!(u16::from_be_bytes([pkt[4], pkt[5]]), 25); // messageSize
        assert_eq!(u16::from_be_bytes([pkt[6], pkt[7]]), 38); // flag
        assert_eq!(u16::from_be_bytes([pkt[8], pkt[9]]), 0xA115); // MSGCODE_LOGIN_PASSPORT_REQ
        assert_eq!(u32::from_be_bytes([pkt[10], pkt[11], pkt[12], pkt[13]]), 1000);
        assert_eq!(pkt[14], 4); // "ab" in UTF-16BE
        assert_eq!(&pkt[15..19], &[0, b'a', 0, b'b']);
        assert_eq!(pkt[19], 5); // 0x00 + "12" in UTF-16BE
        assert_eq!(&pkt[20..25], &[0x00, 0, b'1', 0, b'2']);
    }

    #[test]
    fn logout_request_matches_esb_a013_spec() {
        let pkt = encode_logout_request();
        assert_eq!(pkt, vec![0x05, 0x00, 0xBE, 0xB0, 0x00, 0x0A, 0x00, 0x20, 0xA0, 0x13]);
    }

    #[test]
    fn decode_login_response_parses_success_and_custom_errors() {
        let mut ok_pkt = Vec::new();
        ok_pkt.extend_from_slice(&MSGCODE_LOGIN_PASSPORT_RSP.to_be_bytes());
        ok_pkt.push(0); // error_code = 0
        ok_pkt.extend_from_slice(&12345678u32.to_be_bytes()); // skyId
        let acct = encode_utf16be("tester");
        ok_pkt.push(acct.len() as u8);
        ok_pkt.extend_from_slice(&acct);
        let nick = encode_utf16be("大侠");
        ok_pkt.push(nick.len() as u8);
        ok_pkt.extend_from_slice(&nick);
        ok_pkt.extend_from_slice(&7u16.to_be_bytes()); // headIcon
        ok_pkt.push(1); // sex
        ok_pkt.push(25); // age
        ok_pkt.push(0); // province len
        ok_pkt.push(3); // token len
        ok_pkt.extend_from_slice(&[1, 2, 3]);
        ok_pkt.extend_from_slice(&[0u8; 24]); // fixed password
        ok_pkt.push(2);
        ok_pkt.extend_from_slice(&[0xAA, 0xBB]);

        let parsed = decode_login_response(&ok_pkt).unwrap().unwrap();
        assert_eq!(parsed.error_code, 0);
        assert_eq!(parsed.sky_id, 12345678);
        assert_eq!(parsed.account_name, "tester");
        assert_eq!(parsed.nick_name, "大侠");
        assert_eq!(parsed.head_icon, 7);
        assert_eq!(parsed.token, vec![1, 2, 3]);
        assert_eq!(parsed.encrypted_password, vec![0xAA, 0xBB]);

        // Custom error -99 with UTF-16BE text
        let msg = encode_utf16be("账号异常");
        let mut err_pkt = Vec::new();
        err_pkt.extend_from_slice(&MSGCODE_LOGIN_LOGIN_RSP.to_be_bytes());
        err_pkt.push((-99i8) as u8);
        err_pkt.push(msg.len() as u8);
        err_pkt.extend_from_slice(&msg);
        let err_rsp = decode_login_response(&err_pkt).unwrap().unwrap();
        assert_eq!(err_rsp.error_code, -99);
        assert_eq!(err_rsp.error_message.as_deref(), Some("账号异常"));

        // Password error -2
        let pwd_err = decode_login_response(&[0xA1, 0x16, (-2i8) as u8]).unwrap().unwrap();
        assert_eq!(pwd_err.error_message.as_deref(), Some("密码错误"));
    }

    #[test]
    fn ipaddr_ini_validation_and_sync() {
        let dir = std::env::temp_dir().join(format!("mrp-mopo-ini-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(sync_ipaddr_ini(&dir, "bad-host").is_err());
        assert!(sync_ipaddr_ini(&dir, "127.0.0.1:0").is_err());
        sync_ipaddr_ini(&dir, "192.168.1.10:10000").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("ipaddr.ini")).unwrap(),
            "192.168.1.10:10000"
        );
        fs::create_dir_all(dir.join("gwy")).unwrap();
        // Legacy duplicate under `gwy/ipaddr.ini` must be cleaned up automatically.
        fs::write(dir.join("gwy").join("ipaddr.ini"), b"1.2.3.4:10000").unwrap();
        sync_ipaddr_ini(&dir, "http://sns.elevensky.net:9999").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("ipaddr.ini")).unwrap(),
            "106.14.191.196:20100"
        );
        assert!(!dir.join("gwy").join("ipaddr.ini").exists());
        sync_ipaddr_ini(&dir, "").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("ipaddr.ini")).unwrap(),
            "106.14.191.196:20100"
        );
        assert!(!dir.join("gwy").join("ipaddr.ini").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_tlv_login_codec_matches_moposns_v9108_wire_format() {
        let req = encode_http_tlv_login_request("vita_user", "123456", "320480").unwrap();
        // Verify username (tag 11010003) and PIO password (tag 11010004) exist in TLV stream
        let mut pos = 0usize;
        let mut saw_user = false;
        let mut saw_pwd = false;
        while pos + 8 <= req.len() {
            let tag = u32::from_be_bytes([req[pos], req[pos + 1], req[pos + 2], req[pos + 3]]);
            let len =
                u32::from_be_bytes([req[pos + 4], req[pos + 5], req[pos + 6], req[pos + 7]])
                    as usize;
            pos += 8;
            let val = &req[pos..pos + len];
            pos += len;
            if tag == 11_010_003 {
                assert_eq!(val, b"vita_user");
                saw_user = true;
            } else if tag == 11_010_004 {
                assert_eq!(val, encode_password_pio("123456").as_slice());
                saw_pwd = true;
            }
        }
        assert!(saw_user && saw_pwd);

        // 1. Success response (code = 2000) with nested LoginUserInfo (tag 11020003)
        let mut user_info = Vec::new();
        push_tlv_str(&mut user_info, 11_010_003, "vita_user");
        push_tlv_str(&mut user_info, 11_010_005, "冒泡侠客");
        push_tlv_str(&mut user_info, 11_010_069, "1");
        push_tlv_str(&mut user_info, 11_010_071, "浙江");

        let mut ok_tlv = Vec::new();
        push_tlv_i32(&mut ok_tlv, 1, 2000);
        push_tlv_i32(&mut ok_tlv, 11_010_002, 88664422);
        push_tlv_str(&mut ok_tlv, 11_010_014, "tok_abcdef123456");
        push_tlv_bytes(&mut ok_tlv, 11_020_003, &user_info);

        let parsed = decode_http_tlv_login_response(&ok_tlv).unwrap();
        assert_eq!(parsed.error_code, 0);
        assert_eq!(parsed.sky_id, 88664422);
        assert_eq!(parsed.account_name, "vita_user");
        assert_eq!(parsed.nick_name, "冒泡侠客");
        assert_eq!(parsed.province, "浙江");
        assert_eq!(parsed.token, b"tok_abcdef123456");

        // 2. Account missing (110102) & password mismatch (110143) & rate limit (110140)
        let mut miss_tlv = Vec::new();
        push_tlv_i32(&mut miss_tlv, 1, 110_102);
        let miss = decode_http_tlv_login_response(&miss_tlv).unwrap();
        assert_eq!(miss.error_code, -1);
        assert_eq!(miss.error_message.as_deref(), Some("账号不存在"));

        let mut pwd_tlv = Vec::new();
        push_tlv_i32(&mut pwd_tlv, 1, 110_143);
        let pwd = decode_http_tlv_login_response(&pwd_tlv).unwrap();
        assert_eq!(pwd.error_code, -2);
        assert_eq!(pwd.error_message.as_deref(), Some("密码错误"));

        let mut throttle_tlv = Vec::new();
        push_tlv_i32(&mut throttle_tlv, 1, 110_140);
        push_tlv_str(&mut throttle_tlv, 2, "频繁操作请慢一点");
        let thr = decode_http_tlv_login_response(&throttle_tlv).unwrap();
        assert_eq!(thr.error_code, -99);
        assert_eq!(thr.error_message.as_deref(), Some("频繁操作请慢一点"));
    }

    #[cfg(feature = "skymrp")]
    #[test]
    fn mopo_bridge_default_http_mode_coordinates_dual_http_and_esb_auth() {
        let specs = builtin_mopo_games();
        let wxjwq = specs.iter().find(|g| g.mrp_name == "wxjwq.mrp").unwrap().clone();
        let bridge = MopoBridge::new(
            "13800138000".into(),
            "pass123".into(),
            String::new(),
            specs,
            false,
            Some(wxjwq),
        );
        assert!(bridge.uses_http_login());
        assert_eq!(bridge.phase(), MopoPhase::BootingMainExt);

        // 1. MainExt starts and connects official ESB (106.14.191.196:20100) while HTTP pre-login is in flight
        bridge.on_main_ext_state_change(MAINEXT_STATE_STARTED);
        assert_eq!(bridge.phase(), MopoPhase::ConnectingEsb);
        assert_eq!(
            bridge.pop_event(),
            Some((VM_EVENT_ESB, ESB_SUB_REGISTER, EXT_ID_REGLOGIN))
        );
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_CONNECT, 0)));

        // ESB socket connects before HTTP login finishes: waits for canonical account_name from HTTP
        bridge.on_esb_state_change(ESB_STATE_CONNECTED);
        assert_eq!(bridge.pop_event(), None);

        // 2. HTTP login finishes and maps phone input -> canonical username "player_http", immediately queuing 0xA115
        let mut user_info = Vec::new();
        push_tlv_str(&mut user_info, 11_010_003, "player_http");
        push_tlv_str(&mut user_info, 11_010_005, "段誉");
        let mut ok_tlv = Vec::new();
        push_tlv_i32(&mut ok_tlv, 1, 2000);
        push_tlv_i32(&mut ok_tlv, 11_010_002, 77665544);
        push_tlv_str(&mut ok_tlv, 11_010_014, "token_live_1");
        push_tlv_bytes(&mut ok_tlv, 11_020_003, &user_info);
        bridge.on_http_login_result(decode_http_tlv_login_response(&ok_tlv));

        assert_eq!(bridge.phase(), MopoPhase::LoggingIn);
        assert_eq!(bridge.logged_in_profile(), Some((77665544, "段誉".to_owned())));
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_SEND, 0)));
        let pkt = bridge.take_esb_send_packet().unwrap();
        assert_eq!(pkt.mod_id, EXT_ID_REGLOGIN);
        assert_eq!(
            pkt.data,
            encode_login_request("player_http", "pass123").unwrap()
        );

        // 3. ESB 0xA116 response arrives BEFORE `gameList_init.c` emits initial `ReturnEntryUI(0)`:
        // bridge transitions to LoggedIn and holds pending launch until `ReturnEntryUI(0)` arrives!
        let mut rsp = Vec::new();
        rsp.extend_from_slice(&MSGCODE_LOGIN_PASSPORT_RSP.to_be_bytes());
        rsp.push(0);
        rsp.extend_from_slice(&77665544u32.to_be_bytes());
        let acct = encode_utf16be("player_http");
        rsp.push(acct.len() as u8);
        rsp.extend_from_slice(&acct);
        let nick = encode_utf16be("段誉");
        rsp.push(nick.len() as u8);
        rsp.extend_from_slice(&nick);
        bridge.on_esb_receive_message(EXT_ID_REGLOGIN, &rsp);

        assert_eq!(bridge.phase(), MopoPhase::LoggedIn);
        assert!(!bridge.is_foreground_visible());
        assert_eq!(bridge.pop_event(), None);

        // 4. `gameList_init.c` emits startup `ReturnEntryUI(0)` -> now safe to launch `gwy/wxjwq.mrp`!
        bridge.on_return_entry_ui(0);
        assert_eq!(bridge.phase(), MopoPhase::LaunchingGame);
        assert!(bridge.is_foreground_visible());
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_RETURN_UI, 0)));
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_START_MRP, 1, 0)));

        let param = bridge.get_start_mrp_param(0).unwrap();
        assert_eq!(param.mrp_name, "gwy/wxjwq.mrp");
        assert_eq!(param.depends[0].mrp_name, "gwy/font.mrp");
        assert_eq!(param.depends[1].mrp_name, "gwy/directpay.mrp");
        assert_eq!(bridge.phase(), MopoPhase::InGame);
    }

    #[cfg(feature = "skymrp")]
    #[test]
    fn mopo_bridge_state_machine_drives_custom_esb_login_and_game_launch() {
        let specs = builtin_mopo_games();
        let tlbb = specs.iter().find(|g| g.mrp_name == "tlbb.mrp").unwrap().clone();
        let bridge = MopoBridge::new(
            "player1".into(),
            "pass123".into(),
            "127.0.0.1:10000".into(),
            specs,
            false,
            Some(tlbb),
        );
        assert!(!bridge.uses_http_login());
        assert_eq!(bridge.phase(), MopoPhase::BootingMainExt);
        assert!(!bridge.is_foreground_visible());

        // 1. MainExt starts -> registers EXT_ID_REGLOGIN & connects custom ESB
        bridge.on_main_ext_state_change(MAINEXT_STATE_STARTED);
        assert_eq!(bridge.phase(), MopoPhase::ConnectingEsb);
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_REGISTER, EXT_ID_REGLOGIN)));
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_CONNECT, 0)));

        // 1b. Startup `ReturnEntryUI(0)` from `gameList_init.c` must NOT clobber `ConnectingEsb`!
        bridge.on_return_entry_ui(0);
        assert_eq!(bridge.phase(), MopoPhase::ConnectingEsb);
        assert!(!bridge.take_returned_to_lobby());
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_RETURN_UI, 0)));

        // 1c. JVM reboot (`JVM_WILL_REBOOT` -> `STARTED`) must re-register module 1280 & reconnect ESB
        bridge.on_main_ext_state_change(MAINEXT_STATE_JVM_WILL_REBOOT);
        bridge.on_esb_state_change(6);
        assert_eq!(bridge.phase(), MopoPhase::ConnectingEsb);
        bridge.on_main_ext_state_change(MAINEXT_STATE_STARTED);
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_REGISTER, EXT_ID_REGLOGIN)));
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_CONNECT, 0)));

        // 2. ESB connects -> queues 0xA115 login request & triggers ESB send event
        bridge.on_esb_state_change(ESB_STATE_CONNECTED);
        assert_eq!(bridge.phase(), MopoPhase::LoggingIn);
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_SEND, 0)));
        let pkt = bridge.take_esb_send_packet().unwrap();
        assert_eq!(pkt.mod_id, EXT_ID_REGLOGIN);
        assert_eq!(u16::from_be_bytes([pkt.data[8], pkt.data[9]]), MSGCODE_LOGIN_PASSPORT_REQ);

        // 3. Server responds with 0xA116 success -> auto-triggers vm_event(2000, 1, 0) for tlbb.mrp!
        let mut rsp = Vec::new();
        rsp.extend_from_slice(&MSGCODE_LOGIN_PASSPORT_RSP.to_be_bytes());
        rsp.push(0);
        rsp.extend_from_slice(&998877u32.to_be_bytes());
        let acct = encode_utf16be("player1");
        rsp.push(acct.len() as u8);
        rsp.extend_from_slice(&acct);
        let nick = encode_utf16be("乔峰");
        rsp.push(nick.len() as u8);
        rsp.extend_from_slice(&nick);
        bridge.on_esb_receive_message(EXT_ID_REGLOGIN, &rsp);

        assert_eq!(bridge.phase(), MopoPhase::LaunchingGame);
        assert!(bridge.is_foreground_visible());
        assert_eq!(bridge.logged_in_profile(), Some((998877, "乔峰".to_owned())));
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_START_MRP, 1, 0)));

        let param = bridge.get_start_mrp_param(0).unwrap();
        assert_eq!(param.mrp_name, "gwy/tlbb.mrp");
        assert_eq!(param.depends[0].mrp_name, "gwy/font.mrp");
        assert_eq!(param.depends[1].mrp_name, "gwy/directpay.mrp");
        assert_eq!(param.ext_id, 59392);
        assert_eq!(bridge.phase(), MopoPhase::InGame);

        // 4. Sub-game exits -> notifies gwysns.mrp (2010, 4, 0) & returns to LoggedIn lobby
        bridge.on_return_entry_ui(0);
        assert_eq!(bridge.phase(), MopoPhase::LoggedIn);
        assert!(!bridge.is_foreground_visible());
        assert!(bridge.take_returned_to_lobby());
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_RETURN_UI, 0)));
    }

    fn minimal_mrp_bytes(title: &str) -> Vec<u8> {
        let mut buf = vec![0u8; 240];
        buf[0..4].copy_from_slice(b"MRPG");
        buf[4..8].copy_from_slice(&232u32.to_le_bytes()); // info offset
        buf[8..12].copy_from_slice(&240u32.to_le_bytes()); // declared size
        buf[12..16].copy_from_slice(&240u32.to_le_bytes()); // list offset
        let bytes = title.as_bytes();
        let n = bytes.len().min(23);
        buf[28..28 + n].copy_from_slice(&bytes[..n]);
        buf
    }

    #[test]
    fn mopo_and_library_catalog_are_strictly_isolated_in_both_directions() {
        let base = std::env::temp_dir().join(format!("mrp-mopo-iso-{}", std::process::id()));
        let mythroad = base.join("mythroad");
        let gwy = mythroad.join("gwy");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&gwy).unwrap();

        // Regular single-player game lives in `mythroad/`
        fs::write(mythroad.join("mario.mrp"), minimal_mrp_bytes("Mario")).unwrap();
        // MopO entry & packages placed in `mythroad/` root must NEVER appear in Catalog,
        // and `tlbb.mrp` in `mythroad/` root must NOT be treated as a MopO game in `gwy/`.
        fs::write(mythroad.join("gwyaz.mrp"), minimal_mrp_bytes("MopO")).unwrap();
        fs::write(mythroad.join("tlbb.mrp"), minimal_mrp_bytes("TLBB")).unwrap();
        fs::write(mythroad.join("smscharge.mrp"), minimal_mrp_bytes("SMSC")).unwrap();
        fs::write(mythroad.join("smsbase.mrp"), minimal_mrp_bytes("SMSB")).unwrap();
        // MopO online game in isolated `mythroad/gwy/`
        fs::write(gwy.join("wxjwq.mrp"), minimal_mrp_bytes("WXJWQ")).unwrap();

        // 1. Gallery / Game Library (`Catalog::scan`) sees ONLY `mario.mrp`
        let mut catalog = crate::catalog::Catalog::scan(&mythroad).unwrap();
        let titles: Vec<&str> = catalog.games().iter().map(|g| g.title.as_str()).collect();
        assert_eq!(titles, vec!["Mario"]);

        // 2. MopO game list sees ONLY `mythroad/gwy/` (`wxjwq.mrp` ready and sorted first;
        // `tlbb.mrp` in library root NOT picked up; `mario.mrp` absent)
        let mopo_games = inspect_mopo_games(&mythroad);
        assert!(mopo_games.iter().all(|g| g.mrp_name != "mario.mrp"));
        assert_eq!(mopo_games[0].mrp_name, "wxjwq.mrp", "Option A sorts ready games to the top");
        let wxjwq = mopo_games.iter().find(|g| g.mrp_name == "wxjwq.mrp").unwrap();
        assert!(wxjwq.has_main_mrp);
        assert!(wxjwq.ready);
        let tlbb = mopo_games.iter().find(|g| g.mrp_name == "tlbb.mrp").unwrap();
        assert!(!tlbb.has_main_mrp);
        assert!(!tlbb.ready);

        // 3. `upsert_file` ignores MopO packages so store downloads of MopO files never pollute Library
        catalog.upsert_file(&mythroad.join("tlbb.mrp")).unwrap();
        assert_eq!(catalog.games().len(), 1);
        assert_eq!(catalog.games()[0].title, "Mario");

        // 4. `scan_fast_open` purges stale MopO entries already persisted in a legacy `.catalog_cache.json`
        let mut stale_cache = catalog.cache().clone();
        stale_cache.entries.insert(
            "gwyaz.mrp".into(),
            crate::catalog::CatalogCacheEntry {
                file_size: 240,
                title: "MopO".into(),
                metadata: crate::control::GameMetadata {
                    app_id: None,
                    version: None,
                    vendor: String::new(),
                    description: String::new(),
                    file_name: "gwyaz.mrp".into(),
                    file_size: 240,
                },
            },
        );
        crate::catalog::write_catalog_cache_safe(&mythroad, &stale_cache);
        let fast = crate::catalog::Catalog::scan_fast_open(&mythroad).unwrap();
        let fast_titles: Vec<&str> = fast.games().iter().map(|g| g.title.as_str()).collect();
        assert_eq!(fast_titles, vec!["Mario"]);

        // 5. `find_gwyaz_path` prefers `mythroad/gwy/gwyaz.mrp` when present
        assert_eq!(find_gwyaz_path(&mythroad), Some(mythroad.join("gwyaz.mrp")));
        fs::write(gwy.join("gwyaz.mrp"), minimal_mrp_bytes("MopOGwy")).unwrap();
        assert_eq!(find_gwyaz_path(&mythroad), Some(gwy.join("gwyaz.mrp")));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn getmrpurl_tlv_codec_and_download_plan_match_official_protocol() {
        let req = encode_get_mrp_url_request("240320", &[("wxjwq.mrp", 1128), ("tlbb.mrp", 11)]);
        // Verify screen tag (70010009) and nested item entries (70020003)
        let mut pos = 0usize;
        let mut saw_screen = false;
        let mut seen_items = Vec::new();
        while pos + 8 <= req.len() {
            let tag = u32::from_be_bytes([req[pos], req[pos + 1], req[pos + 2], req[pos + 3]]);
            let len =
                u32::from_be_bytes([req[pos + 4], req[pos + 5], req[pos + 6], req[pos + 7]])
                    as usize;
            pos += 8;
            let val = &req[pos..pos + len];
            pos += len;
            if tag == 70_010_009 {
                assert_eq!(val, b"240320");
                saw_screen = true;
            } else if tag == 70_020_003 {
                let mut sp = 0usize;
                let mut name = String::new();
                let mut ver = 0i32;
                while sp + 8 <= val.len() {
                    let st = u32::from_be_bytes([val[sp], val[sp + 1], val[sp + 2], val[sp + 3]]);
                    let sl = u32::from_be_bytes([
                        val[sp + 4],
                        val[sp + 5],
                        val[sp + 6],
                        val[sp + 7],
                    ]) as usize;
                    sp += 8;
                    let sv = &val[sp..sp + sl];
                    sp += sl;
                    if st == 70_010_020 {
                        name = String::from_utf8_lossy(sv).into_owned();
                    } else if st == 70_010_021 && sl == 4 {
                        ver = i32::from_be_bytes([sv[0], sv[1], sv[2], sv[3]]);
                    }
                }
                seen_items.push((name, ver));
            }
        }
        assert!(saw_screen);
        assert_eq!(
            seen_items,
            vec![("wxjwq.mrp".to_owned(), 1128), ("tlbb.mrp".to_owned(), 11)]
        );

        // Decode synthetic server response
        let mut sub_ok = Vec::new();
        push_tlv_str(&mut sub_ok, 70_010_020, "wxjwq.mrp");
        push_tlv_i32(&mut sub_ok, 70_010_021, 1128);
        push_tlv_i32(&mut sub_ok, 70_010_022, 58816);
        push_tlv_str(&mut sub_ok, 70_010_028, "group1/M01/wxjwq.mrp");
        push_tlv_str(
            &mut sub_ok,
            70_010_029,
            "http://dln.51mopo.com:80/mrpf/group1/M01/wxjwq.mrp",
        );
        let mut sub_empty = Vec::new();
        push_tlv_str(&mut sub_empty, 70_010_020, "missing.mrp");
        push_tlv_i32(&mut sub_empty, 70_010_021, 1);

        let mut rsp = Vec::new();
        push_tlv_i32(&mut rsp, 1, 2000);
        push_tlv_bytes(&mut rsp, 70_020_003, &sub_ok);
        push_tlv_bytes(&mut rsp, 70_020_003, &sub_empty);

        let decoded = decode_get_mrp_url_response(&rsp).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].mrp_name, "wxjwq.mrp");
        assert_eq!(decoded[0].version, 1128);
        assert_eq!(
            decoded[0].download_url,
            "http://dln.51mopo.com:80/mrpf/group1/M01/wxjwq.mrp"
        );

        // Download plan skips bundled font/directpay when gwyaz.mrp is present and skips existing files
        let base = std::env::temp_dir().join(format!("mrp-mopo-dlplan-{}", std::process::id()));
        let mythroad = base.join("mythroad");
        let gwy = mythroad.join("gwy");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&gwy).unwrap();
        fs::write(gwy.join("gwyaz.mrp"), minimal_mrp_bytes("Gwy")).unwrap();
        fs::write(gwy.join("smscharge.mrp"), minimal_mrp_bytes("SMSC")).unwrap();

        let tlbb = builtin_mopo_games()
            .into_iter()
            .find(|g| g.mrp_name == "tlbb.mrp")
            .unwrap();
        let missing_plan = plan_mopo_game_downloads(&mythroad, &tlbb, false);
        let missing_names: Vec<&str> = missing_plan.iter().map(|f| f.mrp_name.as_str()).collect();
        assert_eq!(missing_names, vec!["tlbb.mrp", "smsbase.mrp"]);
        assert_eq!(missing_plan[0].version_240, 11);
        assert_eq!(missing_plan[0].version_320, 15);

        let force_plan = plan_mopo_game_downloads(&mythroad, &tlbb, true);
        let force_names: Vec<&str> = force_plan.iter().map(|f| f.mrp_name.as_str()).collect();
        assert_eq!(force_names, vec!["tlbb.mrp", "smscharge.mrp", "smsbase.mrp"]);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn config_defaults_to_240x320_and_migrates_legacy_unversioned_config() {
        let base = std::env::temp_dir().join(format!("mrp-mopo-cfg-{}", std::process::id()));
        let mythroad = base.join("mythroad");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&mythroad).unwrap();

        // 1. Fresh default config uses 240x320
        assert_eq!(load_mopo_config(&mythroad).resolution, "240x320");

        // 2. Legacy v1 JSON (no configVersion, auto-saved 320x480) migrates cleanly to 240x320
        let legacy = r#"{"account":"hero","password":"","rememberPassword":false,"esbServer":"","resolution":"320x480","lastSkyId":1,"lastNickName":"Ky"}"#;
        fs::write(mopo_config_path(&mythroad), legacy).unwrap();
        let migrated = load_mopo_config(&mythroad);
        assert_eq!(migrated.account, "hero");
        assert_eq!(migrated.resolution, "240x320");
        assert_eq!(migrated.config_version, MOPO_CONFIG_VERSION);

        // 3. Explicit v2 save with 320x480 is preserved on reload
        let mut custom = migrated;
        custom.resolution = "320x480".into();
        save_mopo_config(&mythroad, &custom).unwrap();
        assert_eq!(load_mopo_config(&mythroad).resolution, "320x480");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn official_builtin_and_home_mix_parser_match_8_live_mopo_games() {
        let games = builtin_mopo_games();
        assert_eq!(games.len(), 8);
        let pairs: Vec<(&str, &str)> = games
            .iter()
            .map(|g| (g.title.as_str(), g.mrp_name.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("幻想三国", "sanguo.mrp"),
                ("战场女神", "xaqd.mrp"),
                ("傲剑仙尊", "zsol.mrp"),
                ("诛剑奇侠传", "tlbb.mrp"),
                ("仙剑问情", "wxjwq.mrp"),
                ("主公快跑", "yxlm.mrp"),
                ("苍神劫", "gcsjol.mrp"),
                ("诛剑奇侠传", "xlsbb.mrp"),
            ]
        );

        let sample = br#"{
            "msg": {
                "mrpGridVos": [
                    {
                        "title": "\u5e7b\u60f3\u4e09\u56fd",
                        "parameters": "{\"mrp\":\"sanguo.mrp\",\"ver\":0,\"enter\":99584,\"arg\":\"2\",\"arg1\":\"0\",\"unload\":5,\"depend\":\"font.mrp,cardcharge.mrp,smscharge.mrp,directpay.mrp,smsbase.mrp\"}"
                    },
                    {
                        "title": "\u6218\u573a\u5973\u795e",
                        "parameters": "{\"mrp\":\"xaqd.mrp\",\"ver\":0,\"enter\":125152,\"arg\":\"2\",\"arg1\":\"0\",\"unload\":5,\"depend\":\"font.mrp,directpay.mrp,wm2pet.mrp,wm2.mrp\"}"
                    }
                ]
            }
        }"#;
        let parsed = parse_official_home_mix_games(sample).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].title, "幻想三国");
        assert_eq!(parsed[0].mrp_name, "sanguo.mrp");
        assert_eq!(parsed[0].ext_id, 34048);
        assert_eq!(parsed[0].version, 34);
        assert_eq!(parsed[0].depends.len(), 5);
        assert_eq!(parsed[1].title, "战场女神");
        assert_eq!(parsed[1].mrp_name, "xaqd.mrp");
        assert_eq!(parsed[1].version, 67);
        assert_eq!(parsed[1].depends.len(), 4);
    }

    #[cfg(feature = "skymrp")]
    #[test]
    fn mopo_bridge_avoids_duplicate_esb_login_and_recovers_from_transient_busy_error() {
        let specs = builtin_mopo_games();
        let bridge = MopoBridge::new(
            "player1".into(),
            "pass123".into(),
            "127.0.0.1:10000".into(),
            specs,
            false,
            None,
        );
        bridge.on_main_ext_state_change(MAINEXT_STATE_STARTED);
        let _ = bridge.pop_event();
        let _ = bridge.pop_event();

        // First connected state enqueues exactly one 0xA115 login packet (seq=1)
        bridge.on_esb_state_change(ESB_STATE_CONNECTED);
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_SEND, 0)));
        assert_eq!(bridge.take_esb_send_packet().unwrap().seq_id, 1);

        // Subsequent repeated esbStateChange(4) reconnect ticks must NOT enqueue seq=2
        bridge.on_esb_state_change(ESB_STATE_CONNECTED);
        bridge.on_esb_state_change(ESB_STATE_CONNECTED);
        assert_eq!(bridge.pop_event(), None);
        assert!(bridge.take_esb_send_packet().is_none());

        // Even if a transient -99 ("网络繁忙，请稍候再试") arrives just before the real 0xA116 success,
        // the subsequent success packet recovers cleanly into LoggedIn instead of staying stuck in Error.
        let busy = encode_utf16be("网络繁忙，请稍候再试");
        let mut busy_pkt = vec![0xA1, 0x16, (-99i8) as u8, busy.len() as u8];
        busy_pkt.extend_from_slice(&busy);
        bridge.on_esb_receive_message(EXT_ID_REGLOGIN, &busy_pkt);
        assert_eq!(bridge.phase(), MopoPhase::Error);

        let mut ok_pkt = vec![0xA1, 0x16, 0];
        ok_pkt.extend_from_slice(&100012345u32.to_be_bytes());
        let acct = encode_utf16be("player1");
        ok_pkt.push(acct.len() as u8);
        ok_pkt.extend_from_slice(&acct);
        let nick = encode_utf16be("冒泡侠客");
        ok_pkt.push(nick.len() as u8);
        ok_pkt.extend_from_slice(&nick);
        bridge.on_esb_receive_message(EXT_ID_REGLOGIN, &ok_pkt);

        assert_eq!(bridge.phase(), MopoPhase::LoggedIn);
        assert_eq!(
            bridge.logged_in_profile(),
            Some((100012345, "冒泡侠客".to_owned()))
        );

        // And a trailing duplicate -99 after auth succeeded must be ignored!
        bridge.on_esb_receive_message(EXT_ID_REGLOGIN, &busy_pkt);
        assert_eq!(bridge.phase(), MopoPhase::LoggedIn);

        // If ESB drops while LoggedIn (state=5), bridge auto-reconnects via register + connect.
        bridge.on_esb_state_change(5);
        assert_eq!(bridge.phase(), MopoPhase::ConnectingEsb);
        assert_eq!(
            bridge.pop_event(),
            Some((VM_EVENT_ESB, ESB_SUB_REGISTER, EXT_ID_REGLOGIN))
        );
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_CONNECT, 0)));

        // Reconnect succeeds -> sends single 0xA115 and returns to LoggedIn.
        bridge.on_esb_state_change(ESB_STATE_CONNECTED);
        assert_eq!(bridge.pop_event(), Some((VM_EVENT_ESB, ESB_SUB_SEND, 0)));
        assert!(bridge.take_esb_send_packet().is_some());
        bridge.on_esb_receive_message(EXT_ID_REGLOGIN, &ok_pkt);
        assert_eq!(bridge.phase(), MopoPhase::LoggedIn);
    }

    #[test]
    fn mopo_disk_cache_updates_on_save_and_clears_on_invalidate() {
        let base = std::env::temp_dir().join(format!("mrp-mopo-cache-{}", std::process::id()));
        let mythroad = base.join("mythroad");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(mythroad.join("gwy")).unwrap();

        invalidate_mopo_disk_cache();
        let initial = load_mopo_config_cached(&mythroad);
        assert!(initial.account.is_empty());

        let mut cfg = initial;
        cfg.account = "cache_user".into();
        save_mopo_config(&mythroad, &cfg).unwrap();
        assert_eq!(load_mopo_config_cached(&mythroad).account, "cache_user");

        assert!(!find_gwyaz_cached(&mythroad));
        fs::write(mythroad.join("gwy").join("gwyaz.mrp"), b"MRPG").unwrap();
        // Cache still reflects pre-invalidation value until invalidated.
        assert!(!find_gwyaz_cached(&mythroad));
        invalidate_mopo_disk_cache();
        assert!(find_gwyaz_cached(&mythroad));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mopo_account_json_encrypts_credentials_and_migrates_legacy_plaintext() {
        let base = std::env::temp_dir().join(format!("mrp-mopo-enc-{}", std::process::id()));
        let mythroad = base.join("mythroad");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&mythroad).unwrap();

        // 1. Fresh save encrypts account & password on disk while loading plaintext transparently.
        let cfg = MopoAccountConfig {
            account: "江湖～剑客".into(),
            password: "MySecretPassword!2026".into(),
            remember_password: true,
            esb_server: "".into(),
            resolution: "240x320".into(),
            last_sky_id: 100012345,
            last_nick_name: "冒泡侠客".into(),
            config_version: MOPO_CONFIG_VERSION,
        };
        save_mopo_config(&mythroad, &cfg).unwrap();

        let raw_on_disk = fs::read_to_string(mopo_config_path(&mythroad)).unwrap();
        assert!(!raw_on_disk.contains("江湖"));
        assert!(!raw_on_disk.contains("MySecretPassword"));
        assert!(!raw_on_disk.contains("100012345"));
        assert!(!raw_on_disk.contains("冒泡侠客"));
        let disk_json: serde_json::Value = serde_json::from_str(&raw_on_disk).unwrap();
        assert!(disk_json["account"].as_str().unwrap().starts_with("enc:v1:"));
        assert!(disk_json["password"].as_str().unwrap().starts_with("enc:v1:"));
        assert!(disk_json["lastSkyId"].as_str().unwrap().starts_with("enc:v1:"));
        assert!(disk_json["lastNickName"].as_str().unwrap().starts_with("enc:v1:"));

        let loaded = load_mopo_config(&mythroad);
        assert_eq!(loaded.account, "江湖～剑客");
        assert_eq!(loaded.password, "MySecretPassword!2026");
        assert_eq!(loaded.last_sky_id, 100012345);
        assert_eq!(loaded.last_nick_name, "冒泡侠客");

        // Debug output must never leak account, password, skyId, or nickName.
        let dbg = format!("{loaded:?}");
        assert!(!dbg.contains("江湖"));
        assert!(!dbg.contains("MySecretPassword"));
        assert!(!dbg.contains("100012345"));
        assert!(!dbg.contains("冒泡侠客"));
        assert!(dbg.contains("<redacted>"));

        // 2. rememberPassword=false clears password while keeping account, skyId, nick encrypted.
        let mut no_pwd = loaded.clone();
        no_pwd.remember_password = false;
        save_mopo_config(&mythroad, &no_pwd).unwrap();
        let raw_no_pwd = fs::read_to_string(mopo_config_path(&mythroad)).unwrap();
        let disk_no_pwd: serde_json::Value = serde_json::from_str(&raw_no_pwd).unwrap();
        assert!(disk_no_pwd["account"].as_str().unwrap().starts_with("enc:v1:"));
        assert_eq!(disk_no_pwd["password"].as_str().unwrap(), "");
        assert!(disk_no_pwd["lastSkyId"].as_str().unwrap().starts_with("enc:v1:"));
        assert!(disk_no_pwd["lastNickName"].as_str().unwrap().starts_with("enc:v1:"));
        assert_eq!(load_mopo_config(&mythroad).password, "");

        // 3. Legacy plaintext v2 mopo_account.json (with numeric lastSkyId & plaintext lastNickName)
        //    is read transparently AND auto-migrated in place without resetting 320x480 resolution.
        let legacy = serde_json::json!({
            "account": "legacy_hero",
            "password": "legacy_password_99",
            "rememberPassword": true,
            "esbServer": "",
            "resolution": "320x480",
            "lastSkyId": 1001,
            "lastNickName": "老玩家",
            "configVersion": 2
        });
        fs::write(
            mopo_config_path(&mythroad),
            serde_json::to_vec_pretty(&legacy).unwrap(),
        )
        .unwrap();

        let migrated = load_mopo_config(&mythroad);
        assert_eq!(migrated.account, "legacy_hero");
        assert_eq!(migrated.password, "legacy_password_99");
        assert_eq!(migrated.last_sky_id, 1001);
        assert_eq!(migrated.last_nick_name, "老玩家");
        assert_eq!(migrated.resolution, "320x480");
        assert_eq!(migrated.config_version, MOPO_CONFIG_VERSION);

        let raw_migrated = fs::read_to_string(mopo_config_path(&mythroad)).unwrap();
        assert!(!raw_migrated.contains("legacy_hero"));
        assert!(!raw_migrated.contains("legacy_password_99"));
        assert!(!raw_migrated.contains("1001"));
        assert!(!raw_migrated.contains("老玩家"));
        let disk_migrated: serde_json::Value = serde_json::from_str(&raw_migrated).unwrap();
        assert!(disk_migrated["account"].as_str().unwrap().starts_with("enc:v1:"));
        assert!(disk_migrated["password"].as_str().unwrap().starts_with("enc:v1:"));
        assert!(disk_migrated["lastSkyId"].as_str().unwrap().starts_with("enc:v1:"));
        assert!(disk_migrated["lastNickName"].as_str().unwrap().starts_with("enc:v1:"));

        // 4. Field-swap attacks across account/password/lastSkyId/lastNickName are rejected cleanly.
        let mut tampered = disk_migrated.clone();
        let swapped_acct = tampered["account"].as_str().unwrap().to_owned();
        let swapped_nick = tampered["lastNickName"].as_str().unwrap().to_owned();
        tampered["password"] = serde_json::Value::String(swapped_acct.clone());
        tampered["lastSkyId"] = serde_json::Value::String(swapped_nick);
        tampered["lastNickName"] = serde_json::Value::String(swapped_acct);
        fs::write(
            mopo_config_path(&mythroad),
            serde_json::to_vec_pretty(&tampered).unwrap(),
        )
        .unwrap();
        let after_swap = load_mopo_config(&mythroad);
        assert_eq!(after_swap.account, "legacy_hero");
        assert_eq!(after_swap.password, "");
        assert_eq!(after_swap.last_sky_id, 0);
        assert_eq!(after_swap.last_nick_name, "");

        let _ = fs::remove_dir_all(&base);
    }
}
