//! Platform-agnostic IME coordination shared between PocketJS UI and guest `mr_editCreate`.
//! On PS Vita, the main render thread polls pending requests and drives `SceImeDialog` via `mrp_ime.c`.
use serde::{Deserialize, Serialize};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImeOwner {
    None,
    Ui,
    Guest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImeRequest {
    pub owner: ImeOwner,
    pub title: String,
    pub initial: String,
    pub max_len: usize,
    pub password: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImeUiStatus {
    pub supported: bool,
    /// "idle" | "open" | "confirmed" | "canceled"
    pub status: String,
    pub text: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct T9CandidateDto {
    pub text: String,
    pub consumed_digits: usize,
    pub pinyin: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct T9QueryDto {
    pub syllables: Vec<String>,
    pub candidates: Vec<T9CandidateDto>,
    pub valid: bool,
}

/// Query the shared Rust T9 continuous Pinyin engine for UI soft keyboards.
pub fn t9_query(digits: &str, syllable: Option<&str>) -> T9QueryDto {
    #[cfg(feature = "skymrp")]
    {
        let res = skymrp::t9_pinyin::query_t9(digits, syllable);
        T9QueryDto {
            syllables: res.syllables,
            candidates: res
                .candidates
                .into_iter()
                .map(|c| T9CandidateDto {
                    text: c.text,
                    consumed_digits: c.consumed_digits,
                    pinyin: c.pinyin,
                })
                .collect(),
            valid: res.valid,
        }
    }
    #[cfg(not(feature = "skymrp"))]
    {
        let _ = (digits, syllable);
        T9QueryDto::default()
    }
}

/// Query contextual next-word / next-character associations for UI soft keyboards.
pub fn t9_associate(text: &str) -> Vec<String> {
    #[cfg(feature = "skymrp")]
    {
        skymrp::t9_pinyin::associate_t9(text)
    }
    #[cfg(not(feature = "skymrp"))]
    {
        let _ = text;
        Vec::new()
    }
}

struct ImeCoord {
    pending: Option<ImeRequest>,
    guest_cancel: bool,
    ui_open: bool,
    ui_result: Option<(bool, String)>,
}

impl Default for ImeCoord {
    fn default() -> Self {
        Self {
            pending: None,
            guest_cancel: false,
            ui_open: false,
            ui_result: None,
        }
    }
}

static IME_COORD: OnceLock<Mutex<ImeCoord>> = OnceLock::new();

fn coord() -> &'static Mutex<ImeCoord> {
    IME_COORD.get_or_init(|| Mutex::new(ImeCoord::default()))
}

/// Returns true when the current target supports native PS Vita `SceImeDialog`.
pub fn is_native_ime_supported() -> bool {
    cfg!(target_os = "vita")
}

/// Called by the guest worker thread when `mr_editCreate` opens an edit box.
pub fn request_guest_ime(title: &str, initial: &str, input_type: i32, max_len: usize) {
    if !is_native_ime_supported() {
        return;
    }
    let Ok(mut state) = coord().lock() else {
        return;
    };
    state.guest_cancel = false;
    // Mythroad `MR_EDIT_PASSWORD == 2`
    let password = input_type == 2;
    state.pending = Some(ImeRequest {
        owner: ImeOwner::Guest,
        title: if title.trim().is_empty() {
            "输入文本".to_owned()
        } else {
            title.to_owned()
        },
        initial: initial.to_owned(),
        max_len: max_len.clamp(1, 256),
        password,
    });
}

/// Called by the guest worker thread when `mr_editRelease` / dialog finishes.
pub fn cancel_guest_ime() {
    let Ok(mut state) = coord().lock() else {
        return;
    };
    if matches!(state.pending.as_ref().map(|r| r.owner), Some(ImeOwner::Guest)) {
        state.pending = None;
    }
    state.guest_cancel = true;
}

/// Called by PocketJS UI (`mrp.imeOpen`) to open PS Vita's native keyboard.
pub fn request_ui_ime(
    title: &str,
    initial: &str,
    max_len: usize,
    password: bool,
) -> Result<bool, String> {
    if !is_native_ime_supported() {
        return Ok(false);
    }
    let mut state = coord().lock().map_err(|_| "IME state poisoned".to_owned())?;
    state.ui_result = None;
    state.ui_open = true;
    state.pending = Some(ImeRequest {
        owner: ImeOwner::Ui,
        title: if title.trim().is_empty() {
            "输入内容".to_owned()
        } else {
            title.to_owned()
        },
        initial: initial.to_owned(),
        max_len: max_len.clamp(1, 256),
        password,
    });
    Ok(true)
}

/// Called by PocketJS UI (`mrp.imePoll`) to check whether the native keyboard finished.
pub fn poll_ui_ime() -> ImeUiStatus {
    let supported = is_native_ime_supported();
    let Ok(mut state) = coord().lock() else {
        return ImeUiStatus {
            supported,
            status: "idle".to_owned(),
            text: None,
        };
    };
    if let Some((confirmed, text)) = state.ui_result.take() {
        state.ui_open = false;
        return ImeUiStatus {
            supported,
            status: if confirmed {
                "confirmed".to_owned()
            } else {
                "canceled".to_owned()
            },
            text: if confirmed { Some(text) } else { None },
        };
    }
    if state.ui_open {
        return ImeUiStatus {
            supported,
            status: "open".to_owned(),
            text: None,
        };
    }
    ImeUiStatus {
        supported,
        status: "idle".to_owned(),
        text: None,
    }
}

/// Called by the Vita main render thread each frame to pick up a new IME request.
pub fn take_pending_request() -> Option<ImeRequest> {
    let Ok(mut state) = coord().lock() else {
        return None;
    };
    state.pending.take()
}

/// Called by the Vita main render thread to check if the guest canceled its edit box.
pub fn take_guest_cancel_requested() -> bool {
    let Ok(mut state) = coord().lock() else {
        return false;
    };
    let flag = state.guest_cancel;
    state.guest_cancel = false;
    flag
}

/// Called by the Vita main render thread when `SceImeDialog` finishes for a UI request.
pub fn finish_ui_ime(confirmed: bool, text: String) {
    if let Ok(mut state) = coord().lock() {
        state.ui_open = false;
        state.ui_result = Some((confirmed, text));
    }
}

#[cfg(target_os = "vita")]
pub mod vita_ffi {
    use std::ffi::CString;

    extern "C" {
        fn mrp_ime_open(
            title_utf8: *const std::ffi::c_char,
            initial_utf8: *const std::ffi::c_char,
            max_len: i32,
            is_password: i32,
        ) -> i32;
        fn mrp_ime_poll(out_utf8: *mut std::ffi::c_char, out_cap: usize) -> i32;
        fn mrp_ime_is_open() -> i32;
        fn mrp_ime_close();
    }

    pub fn open(title: &str, initial: &str, max_len: usize, password: bool) -> Result<(), String> {
        let c_title = CString::new(title.replace('\0', "")).map_err(|e| e.to_string())?;
        let c_init = CString::new(initial.replace('\0', "")).map_err(|e| e.to_string())?;
        let rc = unsafe {
            mrp_ime_open(
                c_title.as_ptr(),
                c_init.as_ptr(),
                max_len.clamp(1, 256) as i32,
                if password { 1 } else { 0 },
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(format!("sceImeDialogInit failed: {rc:#x}"))
        }
    }

    /// Returns `None` while still open, `Some(Some(text))` if confirmed, `Some(None)` if canceled.
    pub fn poll() -> Option<Option<String>> {
        let mut buf = [0u8; 1024];
        let rc = unsafe { mrp_ime_poll(buf.as_mut_ptr().cast(), buf.len()) };
        match rc {
            0 => None,
            1 => {
                let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                Some(Some(String::from_utf8_lossy(&buf[..end]).into_owned()))
            }
            _ => Some(None),
        }
    }

    pub fn is_open() -> bool {
        unsafe { mrp_ime_is_open() != 0 }
    }

    pub fn close() {
        unsafe { mrp_ime_close() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_vita_reports_unsupported_and_idle_status() {
        assert!(!is_native_ime_supported());
        assert_eq!(request_ui_ime("账号", "", 32, false), Ok(false));
        let status = poll_ui_ime();
        assert!(!status.supported);
        assert_eq!(status.status, "idle");
        assert_eq!(status.text, None);
    }

    #[test]
    fn finish_ui_ime_delivers_confirmed_and_canceled_once() {
        finish_ui_ime(true, "mopo_user".to_owned());
        let first = poll_ui_ime();
        assert_eq!(first.status, "confirmed");
        assert_eq!(first.text.as_deref(), Some("mopo_user"));
        assert_eq!(poll_ui_ime().status, "idle");

        finish_ui_ime(false, String::new());
        let second = poll_ui_ime();
        assert_eq!(second.status, "canceled");
        assert_eq!(second.text, None);
    }
}
