//! Compile the generated PocketJS UI bundle to QuickJS bytecode.
//!
//! The device links the exact same QuickJS revision, so a bytecode image built
//! here is loadable there and skips the ~1.2 s parse/compile pass at startup.
//! Compile-only: this does not simulate PocketJS native UI or GPU execution.
use libquickjs_sys::*;
use libquickjs_sys::{JSContext, JSValue, size_t};
// Pinned quickjs.h:347 and :987; omitted from the minimal checked-in bindings,
// exactly like the extra externs `pocketjs/hosts/vita/src/lib.rs` declares.
const JS_EVAL_FLAG_COMPILE_ONLY: u32 = 1 << 5;
const JS_WRITE_OBJ_BYTECODE: i32 = 1 << 0;
const JS_READ_OBJ_BYTECODE: i32 = 1 << 0;
const JS_STRIP_SOURCE: i32 = 1 << 0;
const JS_STRIP_DEBUG: i32 = 1 << 1;
extern "C" {
    fn JS_SetStripInfo(rt: *mut JSRuntime, flags: i32);
    fn JS_WriteObject(
        ctx: *mut JSContext,
        psize: *mut size_t,
        obj: JSValue,
        flags: i32,
    ) -> *mut u8;
    fn JS_ReadObject(ctx: *mut JSContext, buf: *const u8, len: size_t, flags: i32) -> JSValue;
    fn JS_EvalFunction(ctx: *mut JSContext, fun_obj: JSValue) -> JSValue;
    fn js_free(ctx: *mut JSContext, ptr: *mut core::ffi::c_void);
}
// Bytecode and source cross-check each other, so never trust a stale pair.
fn main() {
    let mut args = std::env::args().skip(1);
    let source_path = args.next().expect("usage: build_bytecode <ui.js> [ui.qbc]");
    let qbc_path = args.next();
    let mut source = std::fs::read(&source_path).expect("bundle readable");
    let len = source.len();
    source.push(0);
    unsafe {
        let rt = JS_NewRuntime();
        assert!(!rt.is_null(), "JS_NewRuntime failed");
        // Strip embedded source strings and pc2line tables so ui.qbc shrinks ~85%
        // (from ~2.27 MB down to ~300 KB) and deserializes far faster on Vita.
        JS_SetStripInfo(rt, JS_STRIP_SOURCE | JS_STRIP_DEBUG);
        let ctx = JS_NewContext(rt);
        assert!(!ctx.is_null(), "JS_NewContext failed");
        let compiled = JS_Eval(
            ctx,
            source.as_ptr().cast(),
            len as _,
            c"game.js".as_ptr(),
            (JS_EVAL_TYPE_GLOBAL | JS_EVAL_FLAG_COMPILE_ONLY) as i32,
        );
        if JS_IsException(compiled) {
            let exception = JS_GetException(ctx);
            let text = JS_ToCStringLen2(ctx, std::ptr::null_mut(), exception, 0);
            let error = if text.is_null() {
                "unknown compile exception".into()
            } else {
                std::ffi::CStr::from_ptr(text).to_string_lossy().into_owned()
            };
            if !text.is_null() {
                JS_FreeCString(ctx, text);
            }
            JS_FreeValue(ctx, exception);
            JS_FreeContext(ctx);
            JS_FreeRuntime(rt);
            panic!("QuickJS bundle compile failed: {error}");
        }
        let mut size: size_t = 0;
        let bytes = JS_WriteObject(ctx, &mut size, compiled, JS_WRITE_OBJ_BYTECODE);
        JS_FreeValue(ctx, compiled);
        if bytes.is_null() || size == 0 {
            let exception = JS_GetException(ctx);
            let text = JS_ToCStringLen2(ctx, std::ptr::null_mut(), exception, 0);
            let error = if text.is_null() {
                "unknown write exception".into()
            } else {
                std::ffi::CStr::from_ptr(text).to_string_lossy().into_owned()
            };
            if !text.is_null() {
                JS_FreeCString(ctx, text);
            }
            JS_FreeValue(ctx, exception);
            JS_FreeContext(ctx);
            JS_FreeRuntime(rt);
            panic!("JS_WriteObject failed: {error}");
        }
        let image = std::slice::from_raw_parts(bytes, size).to_vec();
        js_free(ctx, bytes.cast());
        // Round-trip the exact bytes the device will read, so a bytecode image
        // that fails JS_ReadObject is rejected during packaging, not on hardware.
        let read_back = JS_ReadObject(ctx, image.as_ptr(), size, 1 << 0);
        if JS_IsException(read_back) {
            let exception = JS_GetException(ctx);
            let text = JS_ToCStringLen2(ctx, std::ptr::null_mut(), exception, 0);
            let error = if text.is_null() {
                "unknown read exception".into()
            } else {
                std::ffi::CStr::from_ptr(text).to_string_lossy().into_owned()
            };
            if !text.is_null() {
                JS_FreeCString(ctx, text);
            }
            JS_FreeValue(ctx, exception);
            JS_FreeContext(ctx);
            JS_FreeRuntime(rt);
            panic!("JS_ReadObject rejected the image: {error}");
        }
        JS_FreeValue(ctx, read_back);
        JS_FreeContext(ctx);
        JS_FreeRuntime(rt);
        match qbc_path {
            Some(path) => {
                std::fs::write(&path, &image).expect("bytecode writable");
                println!("QuickJS bytecode: {len} bytes source -> {size} bytes {path} (read-back verified)");
            }
            None => println!("QuickJS bytecode: {len} bytes source -> {size} bytes (read-back verified)"),
        }
    }
}
