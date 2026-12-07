//! Guards the precompiled-bundle contract: the image the packaging step writes
//! must be a `BC_VERSION` 5 QuickJS object that reads back on the same revision.
//! A silent format drift here would blank the device UI, so it is asserted on
//! the host instead of being discovered on hardware.
use libquickjs_sys::*;
use libquickjs_sys::{JSContext, JSValue, size_t};

const JS_EVAL_FLAG_COMPILE_ONLY: u32 = 1 << 5;
const JS_WRITE_OBJ_BYTECODE: i32 = 1 << 0;
const JS_READ_OBJ_BYTECODE: i32 = 1 << 0;

extern "C" {
    fn JS_WriteObject(ctx: *mut JSContext, psize: *mut size_t, obj: JSValue, flags: i32)
        -> *mut u8;
    fn JS_ReadObject(ctx: *mut JSContext, buf: *const u8, len: size_t, flags: i32) -> JSValue;
    fn js_free(ctx: *mut JSContext, ptr: *mut core::ffi::c_void);
}

struct Realm {
    rt: *mut JSRuntime,
    ctx: *mut JSContext,
}

impl Realm {
    fn new() -> Self {
        unsafe {
            let rt = JS_NewRuntime();
            assert!(!rt.is_null());
            let ctx = JS_NewContext(rt);
            assert!(!ctx.is_null());
            Self { rt, ctx }
        }
    }

    fn error(&self) -> String {
        unsafe {
            let value = JS_GetException(self.ctx);
            let mut len: size_t = 0;
            let ptr = JS_ToCStringLen2(self.ctx, &mut len, value, 0);
            let text = if ptr.is_null() {
                String::from("unknown exception")
            } else {
                let bytes = core::slice::from_raw_parts(ptr as *const u8, len);
                let text = String::from_utf8_lossy(bytes).into_owned();
                JS_FreeCString(self.ctx, ptr);
                text
            };
            JS_FreeValue(self.ctx, value);
            text
        }
    }

    /// Mirror of `mrp-vita/bridge/examples/build_bytecode.rs`.
    fn compile(&self, source: &str) -> Vec<u8> {
        unsafe {
            let mut buf = source.as_bytes().to_vec();
            let len = buf.len();
            buf.push(0);
            let compiled = JS_Eval(
                self.ctx,
                buf.as_ptr().cast(),
                len as _,
                c"game.js".as_ptr(),
                (JS_EVAL_TYPE_GLOBAL | JS_EVAL_FLAG_COMPILE_ONLY) as i32,
            );
            assert!(
                !JS_IsException(compiled),
                "compile failed: {}",
                self.error()
            );
            let mut size: size_t = 0;
            let ptr = JS_WriteObject(self.ctx, &mut size, compiled, JS_WRITE_OBJ_BYTECODE);
            JS_FreeValue(self.ctx, compiled);
            assert!(!ptr.is_null() && size > 0, "write failed: {}", self.error());
            let image = core::slice::from_raw_parts(ptr, size).to_vec();
            js_free(self.ctx, ptr.cast());
            image
        }
    }

    fn read(&self, image: &[u8]) -> JSValue {
        unsafe { JS_ReadObject(self.ctx, image.as_ptr(), image.len(), JS_READ_OBJ_BYTECODE) }
    }
}

impl Drop for Realm {
    fn drop(&mut self) {
        unsafe {
            JS_FreeContext(self.ctx);
            JS_FreeRuntime(self.rt);
        }
    }
}

#[test]
fn compiled_bundle_round_trips_as_bc_version_5() {
    let realm = Realm::new();
    let image = realm.compile("globalThis.frame = function frame() {};");
    // The device reader rejects any other version, and the packaging verifier
    // asserts this same leading byte before a VPK is accepted.
    assert_eq!(image[0], 5, "unexpected QuickJS bytecode version");
    let read_back = realm.read(&image);
    assert!(
        !unsafe { JS_IsException(read_back) },
        "read-back failed: {}",
        realm.error()
    );
    unsafe { JS_FreeValue(realm.ctx, read_back) };
}

#[test]
fn truncated_image_is_rejected_instead_of_crashing() {
    let realm = Realm::new();
    let image = realm.compile("globalThis.frame = function frame() {};");
    let rejected = realm.read(&image[..image.len() / 2]);
    assert!(unsafe { JS_IsException(rejected) }, "a truncated image must not load");
    let _ = realm.error();
}

#[test]
fn version_byte_mismatch_is_rejected() {
    let realm = Realm::new();
    let mut image = realm.compile("globalThis.frame = function frame() {};");
    image[0] = 4;
    let rejected = realm.read(&image);
    assert!(unsafe { JS_IsException(rejected) }, "a foreign BC_VERSION must not load");
    let message = realm.error();
    assert!(
        message.contains("invalid version"),
        "unexpected rejection reason: {message}"
    );
}
