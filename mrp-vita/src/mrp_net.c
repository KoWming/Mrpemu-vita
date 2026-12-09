#ifdef __vita__
#include <curl/curl.h>
#include <psp2/sysmodule.h>
#include <psp2/net/net.h>
#include <psp2/net/netctl.h>
#include <psp2/kernel/threadmgr.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int s_net_inited = 0;
static volatile int s_net_lock = 0;
static void *s_net_pool = NULL;

int mrp_net_init(void) {
    if (__atomic_load_n(&s_net_inited, __ATOMIC_ACQUIRE)) return 0;

    while (__atomic_exchange_n(&s_net_lock, 1, __ATOMIC_ACQUIRE) != 0) {
        sceKernelDelayThread(1000);
    }
    if (s_net_inited) {
        __atomic_store_n(&s_net_lock, 0, __ATOMIC_RELEASE);
        return 0;
    }

    int ret = sceSysmoduleLoadModule(SCE_SYSMODULE_NET);
    // Ignore already loaded (0x8002D013)
    if (ret < 0 && (unsigned)ret != 0x8002D013u) {
        // Log/continue
    }

    int pool_size = 2 * 1024 * 1024;
    if (!s_net_pool) {
        s_net_pool = malloc(pool_size);
        if (!s_net_pool) {
            pool_size = 1024 * 1024;
            s_net_pool = malloc(pool_size);
            if (!s_net_pool) {
                __atomic_store_n(&s_net_lock, 0, __ATOMIC_RELEASE);
                return -1;
            }
        }
    }

    SceNetInitParam param;
    param.memory = s_net_pool;
    param.size = pool_size;
    param.flags = 0;
    ret = sceNetInit(&param);
    // Ignore already inited (0x80410110)

    ret = sceNetCtlInit();
    // Ignore already inited (0x80410110)

    CURLcode c_ret = curl_global_init(CURL_GLOBAL_DEFAULT);
    if (c_ret != CURLE_OK) {
        // Keep s_net_pool tracked so retries never leak another 1 MiB buffer.
        __atomic_store_n(&s_net_lock, 0, __ATOMIC_RELEASE);
        return (int)c_ret;
    }

    __atomic_store_n(&s_net_inited, 1, __ATOMIC_RELEASE);
    __atomic_store_n(&s_net_lock, 0, __ATOMIC_RELEASE);
    return 0;
}

typedef struct {
    unsigned char *data;
    size_t size;
    size_t cap;
} mrp_buffer;

static size_t mrp_curl_write_cb(char *ptr, size_t size, size_t nmemb, void *userdata) {
    size_t total = size * nmemb;
    mrp_buffer *buf = (mrp_buffer *)userdata;
    const size_t MAX_DOWNLOAD_SIZE = 64 * 1024 * 1024; // 64 MB maximum package cap
    if (buf->size + total > MAX_DOWNLOAD_SIZE) {
        return 0; // abort transfer if stream exceeds safety cap
    }
    if (buf->size + total > buf->cap) {
        size_t new_cap = (buf->cap == 0) ? 65536 : buf->cap * 2;
        while (new_cap < buf->size + total) {
            new_cap *= 2;
        }
        unsigned char *new_data = (unsigned char *)realloc(buf->data, new_cap);
        if (!new_data) return 0; // abort transfer on OOM
        buf->data = new_data;
        buf->cap = new_cap;
    }
    memcpy(buf->data + buf->size, ptr, total);
    buf->size += total;
    return total;
}

int mrp_http_get(const char *url, void **out_buf, size_t *out_len, long *status_code, char *err_buf, size_t err_len) {
    if (err_buf && err_len > 0) err_buf[0] = '\0';
    if (status_code) *status_code = 0;
    if (out_buf) *out_buf = NULL;
    if (out_len) *out_len = 0;

    if (mrp_net_init() < 0) {
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "network stack init failed");
        return -1;
    }

    CURL *curl = curl_easy_init();
    if (!curl) {
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "curl_easy_init failed");
        return -2;
    }

    mrp_buffer buf = { NULL, 0, 0 };

    curl_easy_setopt(curl, CURLOPT_URL, url);
    curl_easy_setopt(curl, CURLOPT_USERAGENT, "Mozilla/5.0 (PlayStation Vita 3.60)");
    curl_easy_setopt(curl, CURLOPT_IPRESOLVE, CURL_IPRESOLVE_V4);
    curl_easy_setopt(curl, CURLOPT_FOLLOWLOCATION, 1L);
    curl_easy_setopt(curl, CURLOPT_MAXREDIRS, 5L);
    curl_easy_setopt(curl, CURLOPT_NOSIGNAL, 1L);
    curl_easy_setopt(curl, CURLOPT_CONNECTTIMEOUT, 8L);
    curl_easy_setopt(curl, CURLOPT_TIMEOUT, 30L);
    curl_easy_setopt(curl, CURLOPT_LOW_SPEED_LIMIT, 50L);
    curl_easy_setopt(curl, CURLOPT_LOW_SPEED_TIME, 10L);
    curl_easy_setopt(curl, CURLOPT_TCP_KEEPALIVE, 1L);
    FILE *f_ca = fopen("app0:cacert.pem", "r");
    if (f_ca) {
        fclose(f_ca);
        curl_easy_setopt(curl, CURLOPT_CAINFO, "app0:cacert.pem");
        curl_easy_setopt(curl, CURLOPT_SSL_VERIFYPEER, 1L);
        curl_easy_setopt(curl, CURLOPT_SSL_VERIFYHOST, 2L);
    } else {
        f_ca = fopen("ux0:data/Mrpemu/cacert.pem", "r");
        if (f_ca) {
            fclose(f_ca);
            curl_easy_setopt(curl, CURLOPT_CAINFO, "ux0:data/Mrpemu/cacert.pem");
            curl_easy_setopt(curl, CURLOPT_SSL_VERIFYPEER, 1L);
            curl_easy_setopt(curl, CURLOPT_SSL_VERIFYHOST, 2L);
        } else {
            // Fallback when no CA bundle is installed on Vita
            curl_easy_setopt(curl, CURLOPT_SSL_VERIFYPEER, 0L);
            curl_easy_setopt(curl, CURLOPT_SSL_VERIFYHOST, 0L);
        }
    }
    curl_easy_setopt(curl, CURLOPT_SSLVERSION, CURL_SSLVERSION_TLSv1_2);
    curl_easy_setopt(curl, CURLOPT_BUFFERSIZE, 64 * 1024);
    curl_easy_setopt(curl, CURLOPT_WRITEFUNCTION, mrp_curl_write_cb);
    curl_easy_setopt(curl, CURLOPT_WRITEDATA, &buf);

    struct curl_slist *headers = NULL;
    headers = curl_slist_append(headers, "Accept: */*");
    curl_easy_setopt(curl, CURLOPT_HTTPHEADER, headers);

    CURLcode res = curl_easy_perform(curl);
    long http_status = 0;
    curl_easy_getinfo(curl, CURLINFO_RESPONSE_CODE, &http_status);
    if (status_code) *status_code = http_status;

    curl_slist_free_all(headers);
    curl_easy_cleanup(curl);

    if (res != CURLE_OK) {
        if (buf.data) free(buf.data);
        if (err_buf && err_len > 0) {
            snprintf(err_buf, err_len, "curl error %d: %s", (int)res, curl_easy_strerror(res));
        }
        return (int)res;
    }

    if (http_status < 200 || http_status >= 300) {
        if (buf.data) free(buf.data);
        if (err_buf && err_len > 0) {
            snprintf(err_buf, err_len, "HTTP status %ld", http_status);
        }
        return -3;
    }

    if (out_buf) *out_buf = buf.data;
    if (out_len) *out_len = buf.size;
    return 0;
}

int mrp_http_post(
    const char *url,
    const void *body,
    size_t body_len,
    const char *content_type,
    const char *host_header,
    void **out_buf,
    size_t *out_len,
    long *status_code,
    char *err_buf,
    size_t err_len
) {
    if (err_buf && err_len > 0) err_buf[0] = '\0';
    if (status_code) *status_code = 0;
    if (out_buf) *out_buf = NULL;
    if (out_len) *out_len = 0;

    if (!url || (!body && body_len > 0)) {
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "invalid arguments");
        return -1;
    }
    if (mrp_net_init() < 0) {
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "network stack init failed");
        return -1;
    }

    CURL *curl = curl_easy_init();
    if (!curl) {
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "curl_easy_init failed");
        return -2;
    }

    mrp_buffer buf = { NULL, 0, 0 };

    curl_easy_setopt(curl, CURLOPT_URL, url);
    curl_easy_setopt(curl, CURLOPT_USERAGENT, "Apache-HttpClient/UNAVAILABLE (java 1.4)");
    curl_easy_setopt(curl, CURLOPT_IPRESOLVE, CURL_IPRESOLVE_V4);
    curl_easy_setopt(curl, CURLOPT_NOSIGNAL, 1L);
    curl_easy_setopt(curl, CURLOPT_CONNECTTIMEOUT, 8L);
    curl_easy_setopt(curl, CURLOPT_TIMEOUT, 15L);
    curl_easy_setopt(curl, CURLOPT_POST, 1L);
    curl_easy_setopt(curl, CURLOPT_POSTFIELDS, body ? body : "");
    curl_easy_setopt(curl, CURLOPT_POSTFIELDSIZE, (long)body_len);
    curl_easy_setopt(curl, CURLOPT_WRITEFUNCTION, mrp_curl_write_cb);
    curl_easy_setopt(curl, CURLOPT_WRITEDATA, &buf);

    struct curl_slist *headers = NULL;
    headers = curl_slist_append(headers, "Accept: */*");
    headers = curl_slist_append(headers, "Expect:");
    headers = curl_slist_append(headers, "Connection: Close");
    if (content_type && content_type[0] != '\0') {
        char ct_hdr[128];
        snprintf(ct_hdr, sizeof(ct_hdr), "Content-Type: %s", content_type);
        headers = curl_slist_append(headers, ct_hdr);
    }
    if (host_header && host_header[0] != '\0') {
        char h_hdr[128];
        snprintf(h_hdr, sizeof(h_hdr), "Host: %s", host_header);
        headers = curl_slist_append(headers, h_hdr);
    }
    curl_easy_setopt(curl, CURLOPT_HTTPHEADER, headers);

    CURLcode res = curl_easy_perform(curl);
    long http_status = 0;
    curl_easy_getinfo(curl, CURLINFO_RESPONSE_CODE, &http_status);
    if (status_code) *status_code = http_status;

    curl_slist_free_all(headers);
    curl_easy_cleanup(curl);

    if (res != CURLE_OK) {
        if (buf.data) free(buf.data);
        if (err_buf && err_len > 0) {
            snprintf(err_buf, err_len, "curl error %d: %s", (int)res, curl_easy_strerror(res));
        }
        return (int)res;
    }

    if (http_status < 200 || http_status >= 300) {
        if (buf.data) free(buf.data);
        if (err_buf && err_len > 0) {
            snprintf(err_buf, err_len, "HTTP status %ld", http_status);
        }
        return -3;
    }

    if (out_buf) *out_buf = buf.data;
    if (out_len) *out_len = buf.size;
    return 0;
}

typedef struct {
    FILE *fp;
    size_t written;
    unsigned char magic[4];
    size_t magic_len;
    int bad_magic;
    int io_error;
} mrp_file_stream;

static size_t mrp_curl_file_write_cb(char *ptr, size_t size, size_t nmemb, void *userdata) {
    size_t total = size * nmemb;
    if (total == 0) return 0;
    mrp_file_stream *st = (mrp_file_stream *)userdata;
    const size_t MAX_DOWNLOAD_SIZE = 64 * 1024 * 1024;
    if (st->written + total > MAX_DOWNLOAD_SIZE) {
        return 0;
    }
    if (st->magic_len < 4) {
        size_t need = 4 - st->magic_len;
        size_t take = total < need ? total : need;
        memcpy(st->magic + st->magic_len, ptr, take);
        st->magic_len += take;
        if (st->magic_len == 4 && memcmp(st->magic, "MRPG", 4) != 0) {
            st->bad_magic = 1;
            return 0; // abort immediately if server returned HTML / non-MRP payload
        }
    }
    if (fwrite(ptr, 1, total, st->fp) != total) {
        st->io_error = 1;
        return 0;
    }
    st->written += total;
    return total;
}

int mrp_http_download_file(const char *url, const char *dest_path, size_t *out_len, long *status_code, char *err_buf, size_t err_len) {
    if (err_buf && err_len > 0) err_buf[0] = '\0';
    if (status_code) *status_code = 0;
    if (out_len) *out_len = 0;

    if (!url || !dest_path) {
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "invalid arguments");
        return -1;
    }
    if (mrp_net_init() < 0) {
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "network stack init failed");
        return -1;
    }

    FILE *fp = fopen(dest_path, "wb");
    if (!fp) {
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "failed to open destination file");
        return -4;
    }
    setvbuf(fp, NULL, _IOFBF, 64 * 1024);

    CURL *curl = curl_easy_init();
    if (!curl) {
        fclose(fp);
        remove(dest_path);
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "curl_easy_init failed");
        return -2;
    }

    mrp_file_stream st = { fp, 0, {0, 0, 0, 0}, 0, 0, 0 };

    curl_easy_setopt(curl, CURLOPT_URL, url);
    curl_easy_setopt(curl, CURLOPT_USERAGENT, "Mozilla/5.0 (PlayStation Vita 3.60)");
    curl_easy_setopt(curl, CURLOPT_IPRESOLVE, CURL_IPRESOLVE_V4);
    curl_easy_setopt(curl, CURLOPT_FOLLOWLOCATION, 1L);
    curl_easy_setopt(curl, CURLOPT_MAXREDIRS, 5L);
    curl_easy_setopt(curl, CURLOPT_NOSIGNAL, 1L);
    curl_easy_setopt(curl, CURLOPT_CONNECTTIMEOUT, 8L);
    curl_easy_setopt(curl, CURLOPT_TIMEOUT, 30L);
    curl_easy_setopt(curl, CURLOPT_LOW_SPEED_LIMIT, 50L);
    curl_easy_setopt(curl, CURLOPT_LOW_SPEED_TIME, 10L);
    curl_easy_setopt(curl, CURLOPT_TCP_KEEPALIVE, 1L);
    FILE *f_ca = fopen("app0:cacert.pem", "r");
    if (f_ca) {
        fclose(f_ca);
        curl_easy_setopt(curl, CURLOPT_CAINFO, "app0:cacert.pem");
        curl_easy_setopt(curl, CURLOPT_SSL_VERIFYPEER, 1L);
        curl_easy_setopt(curl, CURLOPT_SSL_VERIFYHOST, 2L);
    } else {
        f_ca = fopen("ux0:data/Mrpemu/cacert.pem", "r");
        if (f_ca) {
            fclose(f_ca);
            curl_easy_setopt(curl, CURLOPT_CAINFO, "ux0:data/Mrpemu/cacert.pem");
            curl_easy_setopt(curl, CURLOPT_SSL_VERIFYPEER, 1L);
            curl_easy_setopt(curl, CURLOPT_SSL_VERIFYHOST, 2L);
        } else {
            curl_easy_setopt(curl, CURLOPT_SSL_VERIFYPEER, 0L);
            curl_easy_setopt(curl, CURLOPT_SSL_VERIFYHOST, 0L);
        }
    }
    curl_easy_setopt(curl, CURLOPT_SSLVERSION, CURL_SSLVERSION_TLSv1_2);
    curl_easy_setopt(curl, CURLOPT_BUFFERSIZE, 64 * 1024);
    curl_easy_setopt(curl, CURLOPT_WRITEFUNCTION, mrp_curl_file_write_cb);
    curl_easy_setopt(curl, CURLOPT_WRITEDATA, &st);

    struct curl_slist *headers = NULL;
    headers = curl_slist_append(headers, "Accept: */*");
    curl_easy_setopt(curl, CURLOPT_HTTPHEADER, headers);

    CURLcode res = curl_easy_perform(curl);
    long http_status = 0;
    curl_easy_getinfo(curl, CURLINFO_RESPONSE_CODE, &http_status);
    if (status_code) *status_code = http_status;

    curl_slist_free_all(headers);
    curl_easy_cleanup(curl);

    int flush_err = fflush(fp);
    int close_err = fclose(fp);

    if (st.bad_magic) {
        remove(dest_path);
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "downloaded file is not a valid MRP package (missing MRPG header)");
        return -5;
    }
    if (st.io_error || flush_err != 0 || close_err != 0) {
        remove(dest_path);
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "disk write error while saving package");
        return -6;
    }
    if (res != CURLE_OK) {
        remove(dest_path);
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "curl error %d: %s", (int)res, curl_easy_strerror(res));
        return (int)res;
    }
    if (http_status < 200 || http_status >= 300) {
        remove(dest_path);
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "HTTP status %ld", http_status);
        return -3;
    }
    if (st.written < 16 || st.magic_len < 4 || memcmp(st.magic, "MRPG", 4) != 0) {
        remove(dest_path);
        if (err_buf && err_len > 0) snprintf(err_buf, err_len, "downloaded file is not a valid MRP package (missing MRPG header)");
        return -5;
    }

    if (out_len) *out_len = st.written;
    return 0;
}

void mrp_net_free(void *buf) {
    if (buf) free(buf);
}
#endif
