//! Parse the actual generated bundle with the same QuickJS revision as Vita.
//! Compile-only: this does not simulate PocketJS native UI or GPU execution.
use libquickjs_sys::*;
// Pinned quickjs.h:347; omitted from the minimal generated bindings.
const JS_EVAL_FLAG_COMPILE_ONLY: u32 = 1 << 5;
fn main() {
    let path=std::env::args().nth(1).expect("usage: check_bundle <ui.js>");
    let mut source=std::fs::read(&path).expect("bundle readable");
    let len=source.len(); source.push(0);
    unsafe {
        let rt=JS_NewRuntime(); assert!(!rt.is_null());
        let ctx=JS_NewContext(rt); assert!(!ctx.is_null());
        let value=JS_Eval(ctx,source.as_ptr().cast(),len as _,c"ui.js".as_ptr(),(JS_EVAL_TYPE_GLOBAL|JS_EVAL_FLAG_COMPILE_ONLY) as _);
        if JS_IsException(value) {
            let exception=JS_GetException(ctx);
            let text=JS_ToCStringLen2(ctx,std::ptr::null_mut(),exception,0);
            let error=if text.is_null(){"unknown compile exception".into()}else{std::ffi::CStr::from_ptr(text).to_string_lossy().into_owned()};
            if !text.is_null(){JS_FreeCString(ctx,text);}
            JS_FreeValue(ctx,exception); JS_FreeContext(ctx); JS_FreeRuntime(rt);
            panic!("QuickJS bundle compile failed: {error}");
        }
        JS_FreeValue(ctx,value); JS_FreeContext(ctx); JS_FreeRuntime(rt);
    }
    println!("QuickJS compiled generated UI bundle ({len} bytes); UI execution not tested");
}
