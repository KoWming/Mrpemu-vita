//! Application-owned QuickJS bridge, shared by Linux tests and the Vita host.
//! A runtime stays on one thread. Unregister before freeing its JSContext.
use libquickjs_sys::*;
use mrp_vita_host::{control::Command, session::SessionManager};
use serde::Deserialize;
use std::{cell::RefCell, collections::HashMap, rc::Rc};

// These C entry points exist in the pinned QuickJS header but are not in its
// intentionally small generated Rust bindings. Keep signatures matched to it.
extern "C" {
    fn JS_Throw(ctx:*mut JSContext, value:JSValue)->JSValue;
    fn JS_NewStringLen(ctx:*mut JSContext, text:*const std::ffi::c_char, len:size_t)->JSValue;
    fn JS_ParseJSON(ctx:*mut JSContext, text:*const std::ffi::c_char, len:size_t, filename:*const std::ffi::c_char)->JSValue;
    fn JS_JSONStringify(ctx:*mut JSContext, value:JSValue, replacer:JSValue, space:JSValue)->JSValue;
}
pub type SharedSession = Rc<RefCell<SessionManager>>;
thread_local! {
    static SESSIONS: RefCell<HashMap<usize, SharedSession>> = RefCell::new(HashMap::new());
}
fn session(ctx: *mut JSContext) -> Result<SharedSession, String> {
    SESSIONS.with(|map| map.borrow().get(&(ctx as usize)).cloned())
        .ok_or_else(|| "MRP host binding was detached".into())
}
unsafe fn throw(ctx: *mut JSContext, message: &str) -> JSValue {
    JS_Throw(ctx, JS_NewStringLen(ctx, message.as_ptr().cast(), message.len() as _))
}
const JS_TAG_NULL: i32 = 2;

#[cfg(all(target_pointer_width = "32", not(target_os = "vita")))]
const JS_NULL_VAL: JSValue = (JS_TAG_NULL as u64) << 32;

#[cfg(any(target_pointer_width = "64", target_os = "vita"))]
const JS_NULL_VAL: JSValue = JSValue {
    u: JSValueUnion { uint64: 0 },
    tag: JS_TAG_NULL as i64,
};

unsafe fn json_value<T: serde::Serialize + ?Sized>(ctx: *mut JSContext, value: &T) -> Result<JSValue,String> {
    let mut json = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    let len=json.len(); json.push(0); // QuickJS requires buf[buf_len] == NUL.
    Ok(JS_ParseJSON(ctx, json.as_ptr().cast(), len as _, c"mrp-native".as_ptr()))
}
unsafe fn state_js_value(ctx: *mut JSContext, state: &mrp_vita_host::control::State) -> Result<JSValue, String> {
    use mrp_vita_host::control::Phase;
    let obj = JS_NewObject(ctx);
    if JS_IsException(obj) {
        return Err("could not allocate state object".into());
    }
    let phase_str = match state.phase {
        Phase::Idle => "idle",
        Phase::Loading => "loading",
        Phase::Running => "running",
        Phase::Paused => "paused",
        Phase::Stopping => "stopping",
        Phase::Error => "error",
    };
    let phase_val = JS_NewStringLen(ctx, phase_str.as_ptr().cast(), phase_str.len() as _);
    if JS_SetPropertyStr(ctx, obj, c"phase".as_ptr(), phase_val) < 0 {
        JS_FreeValue(ctx, obj);
        return Err("could not set state.phase".into());
    }
    let game_id_val = match state.game_id.as_deref() {
        Some(id) => JS_NewStringLen(ctx, id.as_ptr().cast(), id.len() as _),
        None => JS_NULL_VAL,
    };
    if JS_SetPropertyStr(ctx, obj, c"gameId".as_ptr(), game_id_val) < 0 {
        JS_FreeValue(ctx, obj);
        return Err("could not set state.gameId".into());
    }
    let error_val = match state.error.as_deref() {
        Some(err) => JS_NewStringLen(ctx, err.as_ptr().cast(), err.len() as _),
        None => JS_NULL_VAL,
    };
    if JS_SetPropertyStr(ctx, obj, c"error".as_ptr(), error_val) < 0 {
        JS_FreeValue(ctx, obj);
        return Err("could not set state.error".into());
    }
    if state.catalog_version != 0 {
        if JS_SetPropertyStr(ctx, obj, c"catalogVersion".as_ptr(), JS_NewInt32(ctx, state.catalog_version as i32)) < 0 {
            JS_FreeValue(ctx, obj);
            return Err("could not set state.catalogVersion".into());
        }
    }
    Ok(obj)
}
unsafe fn parse_json_arg<T: serde::de::DeserializeOwned>(ctx: *mut JSContext, value: JSValue) -> Result<T, String> {
    let encoded = JS_JSONStringify(ctx, value, JS_UNDEFINED, JS_UNDEFINED);
    if JS_IsException(encoded) {
        JS_FreeValue(ctx, JS_GetException(ctx));
        return Err("argument could not be serialized".into());
    }
    let mut len: size_t = 0;
    let text = JS_ToCStringLen2(ctx, &mut len, encoded, 0);
    if text.is_null() {
        JS_FreeValue(ctx, JS_GetException(ctx));
        JS_FreeValue(ctx, encoded);
        return Err("argument must be a JSON value".into());
    }
    let result = if len > 65536 {
        Err("argument exceeds size limit".into())
    } else {
        serde_json::from_slice(std::slice::from_raw_parts(text.cast::<u8>(), len as usize)).map_err(|e| e.to_string())
    };
    JS_FreeCString(ctx, text);
    JS_FreeValue(ctx, encoded);
    result
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchStoreArgs {
    source: String,
    #[serde(default)]
    search: String,
    #[serde(default = "default_page")]
    page: usize,
    #[serde(default = "default_page_size", alias = "page_size")]
    page_size: usize,
}
fn default_page() -> usize { 1 }
fn default_page_size() -> usize { 7 }

#[derive(Deserialize)]
struct DownloadGameArgs {
    url: String,
    filename: String,
}

#[derive(Deserialize)]
struct DeleteGameArgs {
    id: String,
}

#[derive(Deserialize)]
struct RenameGameArgs {
    id: String,
    #[serde(rename = "newName")]
    new_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MopoLoginArgs {
    account: String,
    password: String,
    #[serde(default)]
    esb_server: String,
    #[serde(default)]
    resolution: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MopoLaunchGameArgs {
    mrp_name: String,
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    esb_server: Option<String>,
    #[serde(default)]
    resolution: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct MopoLaunchDirectArgs {
    #[serde(default)]
    esb_server: Option<String>,
    #[serde(default)]
    resolution: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MopoDownloadGameArgs {
    mrp_name: String,
    #[serde(default)]
    resolution: Option<String>,
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImeOpenArgs {
    #[serde(default)]
    title: String,
    #[serde(default)]
    initial: String,
    #[serde(default = "default_ime_max_len")]
    max_len: usize,
    #[serde(default)]
    password: bool,
}
fn default_ime_max_len() -> usize { 64 }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T9QueryArgs {
    #[serde(default)]
    digits: String,
    #[serde(default)]
    syllable: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T9AssociateArgs {
    #[serde(default)]
    text: String,
}

unsafe fn command_value(ctx: *mut JSContext, value: JSValue) -> Result<Command,String> {
    parse_json_arg(ctx, value)
}
unsafe fn invoke(ctx: *mut JSContext, op: u8, argc: i32, argv: *mut JSValue) -> Result<JSValue,String> {
    let command = if op == 2 {
        if argc != 1 || argv.is_null() { return Err("command expects one object".into()); }
        Some(command_value(ctx,*argv)?)
    } else { None };
    let shared = session(ctx)?;
    let result = match op {
        0 => {
            let s = shared.try_borrow().map_err(|_| "host is busy")?;
            return json_value(ctx, s.games());
        },
        1 => {
            let s = shared.try_borrow().map_err(|_| "host is busy")?;
            return state_js_value(ctx, s.state());
        },
        2 => {
            let mut s = shared.try_borrow_mut().map_err(|_| "host is busy")?;
            let state = s.command(command.unwrap())?.clone();
            drop(s);
            return state_js_value(ctx, &state);
        },
        3 => {
            if argc != 1 || argv.is_null() { return Err("fetchStore expects one object".into()); }
            let args: FetchStoreArgs = parse_json_arg(ctx, *argv)?;
            let query = mrp_vita_host::store::query_store(&args.source, &args.search, args.page, args.page_size)?;
            serde_json::to_value(query)
        },
        4 => {
            if argc != 1 || argv.is_null() { return Err("downloadGame expects one object".into()); }
            let args: DownloadGameArgs = parse_json_arg(ctx, *argv)?;
            let mut s = shared.try_borrow_mut().map_err(|_| "host is busy")?;
            let dest_dir = s.games_dir();
            let saved = mrp_vita_host::store::download_mrp_file(&args.url, &dest_dir, &args.filename)?;
            s.register_downloaded_file(&saved)?;
            serde_json::to_value(serde_json::json!({
                "ok": true,
                "savedPath": saved.to_string_lossy(),
                "fileName": args.filename,
            }))
        },
        5 => {
            if argc != 1 || argv.is_null() { return Err("deleteGame expects one object".into()); }
            let args: DeleteGameArgs = parse_json_arg(ctx, *argv)?;
            let mut s = shared.try_borrow_mut().map_err(|_| "host is busy")?;
            s.delete_game(&args.id)?;
            serde_json::to_value(serde_json::json!({ "ok": true }))
        },
        6 => {
            if argc != 1 || argv.is_null() { return Err("renameGame expects one object".into()); }
            let args: RenameGameArgs = parse_json_arg(ctx, *argv)?;
            let mut s = shared.try_borrow_mut().map_err(|_| "host is busy")?;
            s.rename_game(&args.id, &args.new_name)?;
            serde_json::to_value(serde_json::json!({ "ok": true }))
        },
        7 => {
            let s = shared.try_borrow().map_err(|_| "host is busy")?;
            let settings = s.get_settings();
            drop(s);
            return json_value(ctx, &settings);
        },
        8 => {
            if argc != 1 || argv.is_null() { return Err("saveSettings expects one object".into()); }
            let settings: mrp_vita_host::settings::EmulatorSettings = parse_json_arg(ctx, *argv)?;
            let mut s = shared.try_borrow_mut().map_err(|_| "host is busy")?;
            s.save_settings(&settings)?;
            serde_json::to_value(serde_json::json!({ "ok": true }))
        },
        9 => {
            mrp_vita_host::audio_player::play_test_chime();
            serde_json::to_value(serde_json::json!({ "ok": true }))
        },
        10 => {
            let fps = {
                let s = shared.try_borrow().map_err(|_| "host is busy")?;
                s.current_fps()
            };
            return Ok(JS_NewFloat64(ctx, fps as f64));
        },
        11 => {
            return json_value(ctx, &mrp_vita_host::settings::is_pure_keys());
        },
        12 => {
            if argc != 1 || argv.is_null() { return Err("setPureKeys expects one boolean".into()); }
            let open: bool = parse_json_arg(ctx, *argv)?;
            mrp_vita_host::settings::set_pure_keys(open);
            return json_value(ctx, &open);
        },
        13 => {
            return Ok(JS_NewFloat64(ctx, mrp_vita_host::settings::get_wing_press_mask() as f64));
        },
        14 => {
            return Ok(JS_NewInt32(ctx, mrp_vita_host::settings::get_settings_version() as i32));
        },
        15 => {
            let status = {
                let s = shared.try_borrow().map_err(|_| "host is busy")?;
                s.mopo_status()
            };
            return json_value(ctx, &status);
        },
        16 => {
            let cfg = {
                let s = shared.try_borrow().map_err(|_| "host is busy")?;
                s.mopo_get_config()
            };
            return json_value(ctx, &cfg);
        },
        17 => {
            if argc != 1 || argv.is_null() { return Err("mopoSaveConfig expects one object".into()); }
            let cfg: mrp_vita_host::mopo::MopoAccountConfig = parse_json_arg(ctx, *argv)?;
            let saved = {
                let mut s = shared.try_borrow_mut().map_err(|_| "host is busy")?;
                s.mopo_save_config(&cfg)?
            };
            return json_value(ctx, &saved);
        },
        18 => {
            if argc != 1 || argv.is_null() { return Err("mopoLogin expects one object".into()); }
            let args: MopoLoginArgs = parse_json_arg(ctx, *argv)?;
            let status = {
                let mut s = shared.try_borrow_mut().map_err(|_| "host is busy")?;
                s.mopo_login(&args.account, &args.password, &args.esb_server, args.resolution.as_deref())?
            };
            return json_value(ctx, &status);
        },
        19 => {
            let status = {
                let mut s = shared.try_borrow_mut().map_err(|_| "host is busy")?;
                s.mopo_logout()
            };
            return json_value(ctx, &status);
        },
        20 => {
            if argc != 1 || argv.is_null() { return Err("mopoLaunchGame expects one object".into()); }
            let args: MopoLaunchGameArgs = parse_json_arg(ctx, *argv)?;
            let status = {
                let mut s = shared.try_borrow_mut().map_err(|_| "host is busy")?;
                s.mopo_launch_game(
                    &args.mrp_name,
                    args.account.as_deref(),
                    args.password.as_deref(),
                    args.esb_server.as_deref(),
                    args.resolution.as_deref(),
                )?
            };
            return json_value(ctx, &status);
        },
        21 => {
            let args: MopoLaunchDirectArgs = if argc >= 1 && !argv.is_null() {
                parse_json_arg(ctx, *argv)?
            } else {
                MopoLaunchDirectArgs::default()
            };
            let status = {
                let mut s = shared.try_borrow_mut().map_err(|_| "host is busy")?;
                s.mopo_launch_direct(args.esb_server.as_deref(), args.resolution.as_deref())?
            };
            return json_value(ctx, &status);
        },
        22 => {
            if argc != 1 || argv.is_null() { return Err("imeOpen expects one object".into()); }
            let args: ImeOpenArgs = parse_json_arg(ctx, *argv)?;
            let opened = mrp_vita_host::ime::request_ui_ime(
                &args.title,
                &args.initial,
                args.max_len,
                args.password,
            )?;
            return json_value(ctx, &serde_json::json!({
                "opened": opened,
                "supported": mrp_vita_host::ime::is_native_ime_supported(),
            }));
        },
        23 => {
            let status = mrp_vita_host::ime::poll_ui_ime();
            return json_value(ctx, &status);
        },
        24 => {
            if argc != 1 || argv.is_null() { return Err("mopoDownloadGame expects one object".into()); }
            let args: MopoDownloadGameArgs = parse_json_arg(ctx, *argv)?;
            let status = {
                let mut s = shared.try_borrow_mut().map_err(|_| "host is busy")?;
                s.mopo_download_game(&args.mrp_name, args.resolution.as_deref(), args.force)?
            };
            return json_value(ctx, &status);
        },
        25 => {
            if argc != 1 || argv.is_null() { return Err("t9Query expects one object".into()); }
            let args: T9QueryArgs = parse_json_arg(ctx, *argv)?;
            let result = mrp_vita_host::ime::t9_query(&args.digits, args.syllable.as_deref());
            return json_value(ctx, &result);
        },
        26 => {
            if argc != 1 || argv.is_null() { return Err("t9Associate expects one object".into()); }
            let args: T9AssociateArgs = parse_json_arg(ctx, *argv)?;
            let result = mrp_vita_host::ime::t9_associate(&args.text);
            return json_value(ctx, &result);
        },
        _ => return Err("unknown host operation".into()),
    }.map_err(|e| e.to_string())?;
    // JS allocations happen after native borrows have been dropped.
    json_value(ctx,&result)
}
unsafe fn dispatch(ctx:*mut JSContext, op:u8, argc:i32, argv:*mut JSValue)->JSValue {
    #[cfg(panic="unwind")]
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| invoke(ctx,op,argc,argv)))
        .unwrap_or_else(|_| Err("native MRP bridge panicked".into()));
    #[cfg(not(panic="unwind"))]
    let result = invoke(ctx,op,argc,argv);
    match result { Ok(value)=>value, Err(error)=>throw(ctx,&error) }
}
unsafe extern "C" fn list(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,0,argc,argv) }
unsafe extern "C" fn state(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,1,argc,argv) }
unsafe extern "C" fn command(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,2,argc,argv) }
unsafe extern "C" fn fetch_store(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,3,argc,argv) }
unsafe extern "C" fn download_game(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,4,argc,argv) }
unsafe extern "C" fn delete_game(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,5,argc,argv) }
unsafe extern "C" fn rename_game(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,6,argc,argv) }
unsafe extern "C" fn get_settings(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,7,argc,argv) }
unsafe extern "C" fn save_settings(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,8,argc,argv) }
unsafe extern "C" fn test_audio(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,9,argc,argv) }
unsafe extern "C" fn get_fps(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,10,argc,argv) }
unsafe extern "C" fn get_pure_keys(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,11,argc,argv) }
unsafe extern "C" fn set_pure_keys(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,12,argc,argv) }
unsafe extern "C" fn get_wing_press_mask(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,13,argc,argv) }
unsafe extern "C" fn get_settings_version(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,14,argc,argv) }
unsafe extern "C" fn mopo_get_status(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,15,argc,argv) }
unsafe extern "C" fn mopo_get_config(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,16,argc,argv) }
unsafe extern "C" fn mopo_save_config(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,17,argc,argv) }
unsafe extern "C" fn mopo_login(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,18,argc,argv) }
unsafe extern "C" fn mopo_logout(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,19,argc,argv) }
unsafe extern "C" fn mopo_launch_game(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,20,argc,argv) }
unsafe extern "C" fn mopo_launch_direct(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,21,argc,argv) }
unsafe extern "C" fn ime_open(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,22,argc,argv) }
unsafe extern "C" fn ime_poll(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,23,argc,argv) }
unsafe extern "C" fn mopo_download_game(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,24,argc,argv) }
unsafe extern "C" fn t9_query(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,25,argc,argv) }
unsafe extern "C" fn t9_associate(ctx:*mut JSContext,_this:JSValue,argc:i32,argv:*mut JSValue)->JSValue { dispatch(ctx,26,argc,argv) }

/// Install before UI eval; one binding per context. Caller owns context lifetime.
pub unsafe fn register(ctx:*mut JSContext, global:JSValue, shared:SharedSession)->Result<(),String> {
    if ctx.is_null() { return Err("null JSContext".into()); }
    let exists=SESSIONS.with(|m| m.borrow().contains_key(&(ctx as usize)));
    if exists { return Err("MRP bridge already registered".into()); }
    let object=JS_NewObject(ctx);
    if JS_IsException(object) { return Err("could not allocate MRP namespace".into()); }
    JS_SetPropertyStr(ctx,object,c"apiVersion".as_ptr(),JS_NewInt32(ctx,1));
    for (name,f,nargs) in [
        (c"listGames",list as unsafe extern "C" fn(*mut JSContext,JSValue,i32,*mut JSValue)->JSValue,0),
        (c"getState",state,0), (c"command",command,1),
        (c"fetchStore",fetch_store,1),
        (c"downloadGame",download_game,1),
        (c"deleteGame",delete_game,1),
        (c"renameGame",rename_game,1),
        (c"getSettings",get_settings,0),
        (c"saveSettings",save_settings,1),
        (c"testAudio",test_audio,0),
        (c"getFps",get_fps,0),
        (c"getPureKeys",get_pure_keys,0),
        (c"setPureKeys",set_pure_keys,1),
        (c"getWingPressMask",get_wing_press_mask,0),
        (c"getSettingsVersion",get_settings_version,0),
        (c"mopoGetStatus",mopo_get_status,0),
        (c"mopoGetConfig",mopo_get_config,0),
        (c"mopoSaveConfig",mopo_save_config,1),
        (c"mopoLogin",mopo_login,1),
        (c"mopoLogout",mopo_logout,0),
        (c"mopoLaunchGame",mopo_launch_game,1),
        (c"mopoLaunchDirect",mopo_launch_direct,1),
        (c"mopoDownloadGame",mopo_download_game,1),
        (c"t9Query",t9_query,1),
        (c"t9Associate",t9_associate,1),
        (c"imeOpen",ime_open,1),
        (c"imePoll",ime_poll,0),
    ] {
        let function=JS_NewCFunction2(ctx,Some(f),name.as_ptr(),nargs,JS_CFUNC_generic,0);
        if JS_SetPropertyStr(ctx,object,name.as_ptr(),function)<0 { JS_FreeValue(ctx,object); return Err("could not register MRP method".into()); }
    }
    if JS_SetPropertyStr(ctx,global,c"mrp".as_ptr(),object)<0 { return Err("could not publish MRP namespace".into()); }
    SESSIONS.with(|m| m.borrow_mut().insert(ctx as usize,shared));
    Ok(())
}
/// Old retained JS functions will return an error after this call.
pub fn unregister(ctx:*mut JSContext) { SESSIONS.with(|m| m.borrow_mut().remove(&(ctx as usize))); }

#[cfg(test)]
#[path = "../../../skymrp-emu/examples/support/fixture.rs"]
mod fixture;

#[cfg(test)]
mod tests {
    use super::*;
    use mrp_vita_host::catalog::Catalog;
    unsafe fn eval_ok(ctx:*mut JSContext, code:&str) {
        let code=std::ffi::CString::new(code).unwrap();
        let value=JS_Eval(ctx,code.as_ptr(),code.as_bytes().len() as _,c"integration".as_ptr(),JS_EVAL_TYPE_GLOBAL as _);
        assert!(!JS_IsException(value),"JS assertion failed: {}",code.to_string_lossy());
        JS_FreeValue(ctx,value);
    }
    fn wait_for(shared:&SharedSession, phase:mrp_vita_host::control::Phase) {
        let deadline=std::time::Instant::now()+std::time::Duration::from_secs(5);
        loop {
            shared.borrow_mut().tick();
            if shared.borrow().state().phase==phase {return;}
            assert!(std::time::Instant::now()<deadline,"session timeout: {:?}",shared.borrow().state());
            std::thread::yield_now();
        }
    }
    static BRIDGE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test] fn js_launches_real_arm_guest_and_controls_its_lifecycle() {
        let _guard = BRIDGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
        use mrp_vita_host::control::Phase;
        let dir=std::env::temp_dir().join(format!("mrp-js-lifecycle-{}",std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fixture.mrp"),super::fixture::package(super::fixture::Mode::Frames)).unwrap();
        let shared=Rc::new(RefCell::new(SessionManager::new(Catalog::scan(&dir).unwrap())));
        let rt=JS_NewRuntime(); let ctx=JS_NewContext(rt); let global=JS_GetGlobalObject(ctx);
        register(ctx,global,shared.clone()).unwrap();
        eval_ok(ctx,"if(mrp.command({type:'start',gameId:mrp.listGames()[0].id}).phase!=='loading')throw 'not queued'");
        wait_for(&shared,Phase::Running);
        assert!(shared.borrow().take_frame().unwrap().is_some());
        eval_ok(ctx,"mrp.command({type:'pause'})"); wait_for(&shared,Phase::Paused);
        eval_ok(ctx,"if(mrp.getState().phase!=='paused')throw 'not paused';mrp.command({type:'resume'})");
        wait_for(&shared,Phase::Running);
        eval_ok(ctx,"mrp.command({type:'stop'})"); wait_for(&shared,Phase::Idle);
        assert!(!shared.borrow().has_worker());
        unregister(ctx); JS_FreeValue(ctx,global); JS_FreeContext(ctx); JS_FreeRuntime(rt);
        }
    }
    #[test] fn real_quickjs_calls_native_host_and_rejects_bad_commands() {
        let _guard = BRIDGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
        mrp_vita_host::settings::reset_current_settings_for_tests();
        let dir=std::env::temp_dir().join(format!("mrp-js-test-{}",std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shared=Rc::new(RefCell::new(SessionManager::new(Catalog::scan(&dir).unwrap())));
        let rt=JS_NewRuntime(); assert!(!rt.is_null());
        let ctx=JS_NewContext(rt); assert!(!ctx.is_null());
        let global=JS_GetGlobalObject(ctx);
        register(ctx,global,shared).unwrap();
        let code=c"if(mrp.apiVersion!==1 || mrp.listGames().length!==0 || mrp.getState().phase!=='idle')throw 'bad state'; let rejected=false;try{mrp.command({type:'start',gameId:'../escape'})}catch(e){rejected=true} if(!rejected)throw 'accepted path'; true";
        let value=JS_Eval(ctx,code.as_ptr(),code.to_bytes().len() as _,c"bridge-test".as_ptr(),JS_EVAL_TYPE_GLOBAL as _);
        assert!(!JS_IsException(value)); JS_FreeValue(ctx,value);
        let code=c"let v0=mrp.getSettingsVersion(); if(mrp.getSettingsVersion()!==v0)throw 'unstable version'; let s=mrp.getSettings(); if(!s.soundEnabled || s.soundVolume!==100)throw 'bad init'; s.soundVolume=75; s.rotation=2; mrp.saveSettings(s); let v1=mrp.getSettingsVersion(); if(v1<=v0)throw 'version did not increment'; let s2=mrp.getSettings(); if(s2.soundVolume!==75 || s2.rotation!==2 || mrp.getSettingsVersion()!==v1)throw 'persist fail'; true";
        let value=JS_Eval(ctx,code.as_ptr(),code.to_bytes().len() as _,c"settings-test".as_ptr(),JS_EVAL_TYPE_GLOBAL as _);
        assert!(!JS_IsException(value)); JS_FreeValue(ctx,value);
        let code=c"let ms=mrp.mopoGetStatus(); if(ms.phase!=='idle' || !Array.isArray(ms.games) || ms.games.length===0 || typeof mrp.mopoDownloadGame!=='function')throw 'bad mopo status'; let cfg0=mrp.mopoGetConfig(); if(cfg0.resolution!=='240x320')throw 'bad default mopo res'; let cfg=mrp.mopoSaveConfig({account:'tester',password:'123456',rememberPassword:true,esbServer:'127.0.0.1:10000',resolution:'240x320'}); if(cfg.account!=='tester' || cfg.password!=='123456')throw 'bad mopo save'; let cfg2=mrp.mopoGetConfig(); if(cfg2.account!=='tester' || cfg2.esbServer!=='127.0.0.1:10000' || cfg2.resolution!=='240x320')throw 'bad mopo load'; let t9=mrp.t9Query({digits:'64426'}); if(!t9.valid || !t9.candidates.length || t9.candidates[0].text!=='\xE4\xBD\xA0\xE5\xA5\xBD')throw 'bad t9Query'; let asc=mrp.t9Associate({text:'\xE4\xBD\xA0'}); if(!Array.isArray(asc) || asc.indexOf('\xE5\xA5\xBD')<0)throw 'bad t9Associate'; let ime=mrp.imePoll(); if(ime.status!=='idle')throw 'bad ime status'; true";
        let value=JS_Eval(ctx,code.as_ptr(),code.to_bytes().len() as _,c"mopo-test".as_ptr(),JS_EVAL_TYPE_GLOBAL as _);
        assert!(!JS_IsException(value)); JS_FreeValue(ctx,value);
        unregister(ctx);
        let code=c"let detached=false;try{mrp.getState()}catch(e){detached=true} if(!detached)throw 'binding still active'; true";
        let value=JS_Eval(ctx,code.as_ptr(),code.to_bytes().len() as _,c"detach-test".as_ptr(),JS_EVAL_TYPE_GLOBAL as _);
        assert!(!JS_IsException(value)); JS_FreeValue(ctx,value);
        JS_FreeValue(ctx,global); JS_FreeContext(ctx); JS_FreeRuntime(rt);
        }
    }
}
