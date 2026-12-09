#ifdef __vita__
#include <psp2/common_dialog.h>
#include <psp2/ime_dialog.h>
#include <stdint.h>
#include <string.h>

#define MRP_IME_MAX_CHARS 256

static SceWChar16 s_title_buf[SCE_IME_DIALOG_MAX_TITLE_LENGTH + 1];
static SceWChar16 s_initial_buf[MRP_IME_MAX_CHARS + 1];
static SceWChar16 s_input_buf[MRP_IME_MAX_CHARS + 1];
static int s_ime_open = 0;
static int s_common_dialog_inited = 0;

static void utf8_to_utf16(const char *src, SceWChar16 *dst, size_t dst_cap) {
    if (!dst || dst_cap == 0) return;
    size_t out = 0;
    if (src) {
        const unsigned char *p = (const unsigned char *)src;
        while (*p && out + 1 < dst_cap) {
            uint32_t cp = 0;
            if (*p < 0x80) {
                cp = *p++;
            } else if ((*p & 0xE0) == 0xC0 && p[1]) {
                cp = ((uint32_t)(p[0] & 0x1F) << 6) | (uint32_t)(p[1] & 0x3F);
                p += 2;
            } else if ((*p & 0xF0) == 0xE0 && p[1] && p[2]) {
                cp = ((uint32_t)(p[0] & 0x0F) << 12)
                   | ((uint32_t)(p[1] & 0x3F) << 6)
                   | (uint32_t)(p[2] & 0x3F);
                p += 3;
            } else if ((*p & 0xF8) == 0xF0 && p[1] && p[2] && p[3]) {
                cp = ((uint32_t)(p[0] & 0x07) << 18)
                   | ((uint32_t)(p[1] & 0x3F) << 12)
                   | ((uint32_t)(p[2] & 0x3F) << 6)
                   | (uint32_t)(p[3] & 0x3F);
                p += 4;
            } else {
                p += 1;
                continue;
            }
            if (cp <= 0xFFFF) {
                dst[out++] = (SceWChar16)cp;
            } else if (cp <= 0x10FFFF && out + 2 < dst_cap) {
                cp -= 0x10000;
                dst[out++] = (SceWChar16)(0xD800 + (cp >> 10));
                dst[out++] = (SceWChar16)(0xDC00 + (cp & 0x3FF));
            }
        }
    }
    dst[out] = 0;
}

static void utf16_to_utf8(const SceWChar16 *src, char *dst, size_t dst_cap) {
    if (!dst || dst_cap == 0) return;
    size_t out = 0;
    if (src) {
        size_t i = 0;
        while (src[i] != 0) {
            uint32_t cp = (uint32_t)src[i++];
            if (cp >= 0xD800 && cp <= 0xDBFF && src[i] >= 0xDC00 && src[i] <= 0xDFFF) {
                uint32_t low = (uint32_t)src[i++];
                cp = 0x10000 + (((cp - 0xD800) << 10) | (low - 0xDC00));
            }
            if (cp < 0x80) {
                if (out + 1 >= dst_cap) break;
                dst[out++] = (char)cp;
            } else if (cp < 0x800) {
                if (out + 2 >= dst_cap) break;
                dst[out++] = (char)(0xC0 | (cp >> 6));
                dst[out++] = (char)(0x80 | (cp & 0x3F));
            } else if (cp < 0x10000) {
                if (out + 3 >= dst_cap) break;
                dst[out++] = (char)(0xE0 | (cp >> 12));
                dst[out++] = (char)(0x80 | ((cp >> 6) & 0x3F));
                dst[out++] = (char)(0x80 | (cp & 0x3F));
            } else {
                if (out + 4 >= dst_cap) break;
                dst[out++] = (char)(0xF0 | (cp >> 18));
                dst[out++] = (char)(0x80 | ((cp >> 12) & 0x3F));
                dst[out++] = (char)(0x80 | ((cp >> 6) & 0x3F));
                dst[out++] = (char)(0x80 | (cp & 0x3F));
            }
        }
    }
    dst[out] = '\0';
}

int mrp_ime_open(const char *title_utf8, const char *initial_utf8, int max_len, int is_password) {
    if (s_ime_open) {
        sceImeDialogAbort();
        sceImeDialogTerm();
        s_ime_open = 0;
    }

    if (!s_common_dialog_inited) {
        SceCommonDialogConfigParam cfg;
        sceCommonDialogConfigParamInit(&cfg);
        (void)sceCommonDialogSetConfigParam(&cfg);
        s_common_dialog_inited = 1;
    }

    if (max_len < 1) max_len = 1;
    if (max_len > MRP_IME_MAX_CHARS) max_len = MRP_IME_MAX_CHARS;

    memset(s_title_buf, 0, sizeof(s_title_buf));
    memset(s_initial_buf, 0, sizeof(s_initial_buf));
    memset(s_input_buf, 0, sizeof(s_input_buf));

    utf8_to_utf16(title_utf8 ? title_utf8 : "", s_title_buf, SCE_IME_DIALOG_MAX_TITLE_LENGTH + 1);
    utf8_to_utf16(initial_utf8 ? initial_utf8 : "", s_initial_buf, (size_t)max_len + 1);

    SceImeDialogParam param;
    sceImeDialogParamInit(&param);
    param.supportedLanguages = 0;
    param.languagesForced = SCE_FALSE;
    param.type = is_password ? SCE_IME_TYPE_BASIC_LATIN : SCE_IME_TYPE_DEFAULT;
    param.option = 0;
    param.textBoxMode = is_password
        ? SCE_IME_DIALOG_TEXTBOX_MODE_PASSWORD
        : SCE_IME_DIALOG_TEXTBOX_MODE_DEFAULT;
    param.dialogMode = SCE_IME_DIALOG_DIALOG_MODE_WITH_CANCEL;
    param.title = s_title_buf;
    param.maxTextLength = (SceUInt32)max_len;
    param.initialText = s_initial_buf;
    param.inputTextBuffer = s_input_buf;

    int ret = sceImeDialogInit(&param);
    if (ret == 0) {
        s_ime_open = 1;
    }
    return ret;
}

int mrp_ime_poll(char *out_utf8, size_t out_cap) {
    if (!s_ime_open) {
        return -1;
    }
    SceCommonDialogStatus status = sceImeDialogGetStatus();
    if (status == SCE_COMMON_DIALOG_STATUS_RUNNING) {
        return 0;
    }
    if (status == SCE_COMMON_DIALOG_STATUS_FINISHED) {
        SceImeDialogResult result;
        memset(&result, 0, sizeof(result));
        sceImeDialogGetResult(&result);
        sceImeDialogTerm();
        s_ime_open = 0;
        if (result.result == SCE_COMMON_DIALOG_RESULT_OK) {
            utf16_to_utf8(s_input_buf, out_utf8, out_cap);
            return 1;
        }
        if (out_utf8 && out_cap > 0) out_utf8[0] = '\0';
        return -1;
    }
    s_ime_open = 0;
    if (out_utf8 && out_cap > 0) out_utf8[0] = '\0';
    return -1;
}

int mrp_ime_is_open(void) {
    return s_ime_open;
}

void mrp_ime_close(void) {
    if (s_ime_open) {
        sceImeDialogAbort();
        sceImeDialogTerm();
        s_ime_open = 0;
    }
}
#endif
