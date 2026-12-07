/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use crate::mem::{ConstPtr, MutPtr};
use crate::mythroad::{
    mr_exit, mr_malloc, mr_timer_start, mr_timer_stop, MrResult, MrRunState, MrUserInfo,
};
use crate::{dsm, font, mrp, Environment};

use lunify::lua50::Dialect;
use mlua::{ffi, FromLuaMulti, Function, IntoLuaMulti, Lua, LuaOptions, StdLib, Table, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::CStr;
use std::os::raw::c_int;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::NonNull;
use std::rc::Rc;
use std::slice;

mod bitmap;
mod chunk_strings;
mod compat;
mod file;
mod sound;
mod sprite;
mod string_pack;
mod tile;

#[cfg(all(test, feature = "embedded"))]
#[path = "lua_context_tests.rs"]
mod context_tests;

pub(crate) struct LuaContext {
    environment: Cell<Option<NonNull<Environment>>>,
    // Every conversion of the active raw pointer to &mut Environment must hold
    // this lease, including native callbacks. Lua can reenter Rust via hooks.
    environment_borrowed: Cell<bool>,
    execution_ended: Cell<bool>,
    callback_logs: Cell<u8>,
    state: Cell<Option<NonNull<ffi::lua_State>>>,
    guest_handle: u32,
    // Native extensions may retain pointers after a Lua API call returns.
    // Keep Guest copies of Host Lua strings alive for the lifetime of the VM.
    retained_strings: RefCell<Vec<MutPtr<u8>>>,
    /// Dedicated guest buffer for the active `TimerStart` callback name, replaced
    /// on each `TimerStart` call so 30 FPS games do not leak guest heap strings.
    timer_callback_string: Cell<Option<MutPtr<u8>>>,
    open_files: RefCell<HashSet<u32>>,
    shutdown_requested: Cell<bool>,
}

pub(crate) type SharedLuaContext = Rc<LuaContext>;

pub(crate) struct LuaRuntime {
    vm: Option<Lua>,
    context: SharedLuaContext,
}

impl LuaRuntime {
    pub(crate) fn new(guest_handle: u32) -> Self {
        Self {
            vm: None,
            context: Rc::new(LuaContext::new(guest_handle)),
        }
    }
}

struct ActiveEnvironmentGuard<'a> {
    context: &'a LuaContext,
}

impl<'a> ActiveEnvironmentGuard<'a> {
    fn install(context: &'a LuaContext, env: &mut Environment) -> Result<Self, String> {
        if context.environment.get().is_some() {
            return Err("Lua runtime already has an active Environment".to_owned());
        }
        context.environment.set(Some(NonNull::from(&mut *env)));
        context.execution_ended.set(false);
        Ok(Self { context })
    }
}

impl Drop for ActiveEnvironmentGuard<'_> {
    fn drop(&mut self) {
        let removed = self.context.environment.take();
        debug_assert!(removed.is_some());
    }
}

struct EnvironmentBorrowGuard<'a>(&'a Cell<bool>);

impl Drop for EnvironmentBorrowGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

impl LuaContext {
    fn borrow_environment(&self) -> mlua::Result<EnvironmentBorrowGuard<'_>> {
        if self.environment_borrowed.replace(true) {
            return Err(mlua::Error::runtime("Reentrant Lua Environment access is not supported"));
        }
        Ok(EnvironmentBorrowGuard(&self.environment_borrowed))
    }
}

struct ActiveLuaStateGuard<'a> {
    context: &'a LuaContext,
    previous: Option<NonNull<ffi::lua_State>>,
}

impl<'a> ActiveLuaStateGuard<'a> {
    unsafe fn install(context: &'a LuaContext, state: *mut ffi::lua_State) -> Self {
        let state = NonNull::new(state).expect("active Lua state must not be null");
        let previous = context.state.replace(Some(state));
        Self { context, previous }
    }
}

impl Drop for ActiveLuaStateGuard<'_> {
    fn drop(&mut self) {
        self.context.state.set(self.previous);
    }
}

impl LuaContext {
    pub(crate) fn new(guest_handle: u32) -> Self {
        Self {
            environment: Cell::new(None),
            environment_borrowed: Cell::new(false),
            execution_ended: Cell::new(false),
            callback_logs: Cell::new(0),
            state: Cell::new(None),
            guest_handle,
            retained_strings: RefCell::new(Vec::new()),
            timer_callback_string: Cell::new(None),
            open_files: RefCell::new(HashSet::new()),
            shutdown_requested: Cell::new(false),
        }
    }

    fn active_environment(&self) -> Option<NonNull<Environment>> {
        self.environment.get()
    }

    pub(crate) fn active_state(&self, guest_handle: u32) -> Option<NonNull<ffi::lua_State>> {
        (guest_handle == self.guest_handle)
            .then(|| self.state.get())
            .flatten()
    }

    pub(crate) fn guest_handle(&self) -> u32 {
        self.guest_handle
    }

    fn retain_string(&self, env: &mut Environment, bytes: &[u8]) -> MutPtr<u8> {
        let ptr = env.mem.alloc_and_write_cstr(bytes);
        self.retained_strings.borrow_mut().push(ptr);
        ptr
    }

    fn set_timer_callback_string(&self, env: &mut Environment, bytes: Option<&[u8]>) -> ConstPtr<u8> {
        if let Some(prev) = self.timer_callback_string.replace(None) {
            env.mem.free(prev.cast_void());
        }
        if let Some(bytes) = bytes {
            let ptr = env.mem.alloc_and_write_cstr(bytes);
            self.timer_callback_string.set(Some(ptr));
            ptr.cast_const()
        } else {
            ConstPtr::null()
        }
    }

    fn clear_retained_strings(&self, env: &mut Environment) {
        if let Some(prev) = self.timer_callback_string.replace(None) {
            env.mem.free(prev.cast_void());
        }
        for ptr in self.retained_strings.borrow_mut().drain(..) {
            env.mem.free(ptr.cast_void());
        }
    }

    fn register_file(&self, handle: u32) {
        self.open_files.borrow_mut().insert(handle);
    }

    fn unregister_file(&self, handle: u32) {
        self.open_files.borrow_mut().remove(&handle);
    }

    fn close_open_files(&self, env: &mut Environment) {
        let handles = self.open_files.borrow_mut().drain().collect::<Vec<_>>();
        for handle in handles {
            if dsm::mr_close(env, handle) != MrResult::Success as i32 {
                log_dbg!("Mythroad: failed to close Lua file handle {handle}");
            }
        }
    }
}

pub(crate) fn start(env: &mut Environment, filename: &str, entry: &str) -> Result<(), String> {
    shutdown(env);
    let context = Rc::clone(&env.mythroad.lua.context);

    let mr_data = dsm::read_current_package_file(env, filename)?;
    let lua = create_lua(Rc::clone(&context))?;
    env.mythroad
        .state
        .vm_state
        .set(&mut env.mem, context.guest_handle());

    let lua_data = match (|| {
        register_apis(&lua, &context).map_err(|err| err.to_string())?;
        register_globals(env, &lua, entry)?;
        convert_chunk(&mr_data)
    })() {
        Ok(lua_data) => lua_data,
        Err(err) => {
            env.mythroad.state.vm_state.set(&mut env.mem, 0);
            return Err(err);
        }
    };
    env.mythroad.lua.vm = Some(lua);
    let result = with_lua(env, |lua| {
        lua.load(lua_data.as_slice())
            .set_name(filename)
            .exec()
            .map_err(|err| format!("failed to execute {filename}: {err}"))
    });
    if result.is_err() {
        if context.execution_ended.get()
            || env.mythroad.state.mr_state.get(&env.mem) == MrRunState::Stop as u32
        {
            shutdown(env);
            return Ok(());
        }
        shutdown(env);
    }
    result
}

pub(crate) fn shutdown(env: &mut Environment) {
    let context = Rc::clone(&env.mythroad.lua.context);
    if context.active_environment().is_some() {
        context.shutdown_requested.set(true);
        return;
    }
    context.shutdown_requested.set(false);
    context.close_open_files(env);
    env.mythroad.lua.vm.take();
    context.clear_retained_strings(env);
    env.mythroad.state.vm_state.set(&mut env.mem, 0);
}

pub(crate) fn with_lua<R>(
    env: &mut Environment,
    f: impl FnOnce(&Lua) -> Result<R, String>,
) -> Result<R, String> {
    let context = Rc::clone(&env.mythroad.lua.context);
    let lua = env
        .mythroad
        .lua
        .vm
        .take()
        .ok_or_else(|| "Lua runtime is not initialized".to_owned())?;
    let result = match ActiveEnvironmentGuard::install(&context, env) {
        Ok(_guard) => f(&lua),
        Err(err) => Err(err),
    };
    env.mythroad.lua.vm = Some(lua);
    if context.shutdown_requested.replace(false) {
        shutdown(env);
    }
    result
}

pub(crate) fn call_global<A>(env: &mut Environment, name: &[u8], arguments: A) -> i32
where
    A: IntoLuaMulti,
{
    if env.mythroad.lua.vm.is_none() {
        return MrResult::Ignored as i32;
    }

    let context = &env.mythroad.lua.context;
    if context.callback_logs.get() < 8 {
        context.callback_logs.set(context.callback_logs.get() + 1);
        log!("Mythroad: Lua callback {}", String::from_utf8_lossy(name));
    }
    let result = with_lua(env, |lua| {
        let name = lua.create_string(name).map_err(|err| err.to_string())?;
        let value = lua
            .globals()
            .get::<Value>(name)
            .map_err(|err| err.to_string())?;
        let Value::Function(function) = value else {
            return Ok(false);
        };
        function
            .call::<()>(arguments)
            .map_err(|err| err.to_string())?;
        Ok(true)
    });

    match result {
        Ok(true) => MrResult::Success as i32,
        Ok(false) => MrResult::Success as i32,
        Err(err) => {
            let mr_state = env.mythroad.state.mr_state.get(&env.mem);
            if env.mythroad.lua.context.execution_ended.get()
                || mr_state == MrRunState::Stop as u32 || mr_state == MrRunState::Restart as u32
            {
                MrResult::Success as i32
            } else {
                log!("Mythroad: Lua callback failed: {err}");
                #[cfg(feature = "embedded")]
                env.record_runtime_error(format!(
                    "Mythroad: Lua callback {} failed: {err}",
                    String::from_utf8_lossy(name),
                ));
                env.mythroad
                    .state
                    .mr_state
                    .set(&mut env.mem, MrRunState::Error as u32);
                MrResult::Failed as i32
            }
        }
    }
}

fn with_env<R>(
    context: &LuaContext,
    f: impl FnOnce(&mut Environment) -> mlua::Result<R>,
) -> mlua::Result<R> {
    let _borrow = context.borrow_environment()?;
    let mut env = context
        .active_environment()
        .ok_or_else(|| mlua::Error::runtime("Lua API called outside the active runtime"))?;

    // SAFETY: with_lua suspends its exclusive Environment access while invoking
    // Lua. The lease rejects nested API/native/hook access before creating any
    // reference, and no Environment reference can escape this callback.
    let env = unsafe { env.as_mut() };
    #[cfg(feature = "embedded")]
    if let Err(end) = env.check_execution() {
        context.execution_ended.set(true);
        return Err(mlua::Error::runtime(format!("Guest execution ended: {end:?}")));
    }
    f(env)
}

fn create_lua(context: SharedLuaContext) -> Result<Lua, String> {
    let lua = Lua::new_with(
        StdLib::TABLE | StdLib::STRING | StdLib::MATH,
        LuaOptions::default(),
    )
    .map_err(|err| format!("failed to create Lua VM: {err}"))?;
    lua.set_app_data(Rc::clone(&context));

    #[cfg(feature = "embedded")]
    lua.set_global_hook(
        mlua::HookTriggers::new().every_nth_instruction(1000),
        move |_, _| {
            // with_env checks terminal state and holds a dynamic exclusive lease.
            // Reject reentry rather than dereferencing a pointer already borrowed
            // by a native callback. An ordinary Lua error works with panic=abort.
            with_env(&context, |_| Ok(mlua::VmState::Continue))
        },
    )
    .map_err(|err| format!("failed to install Lua cancellation hook: {err}"))?;

    Ok(lua)
}

fn create_api<A, R, F>(lua: &Lua, context: &SharedLuaContext, callback: F) -> mlua::Result<Function>
where
    A: FromLuaMulti,
    R: IntoLuaMulti,
    F: Fn(&Lua, &mut Environment, A) -> mlua::Result<R> + 'static,
{
    let context = Rc::clone(context);
    let function = lua.create_function(move |lua, arguments| {
        with_env(&context, |env| callback(lua, env, arguments))
    })?;
    Ok(function)
}

fn register_apis(lua: &Lua, context: &SharedLuaContext) -> mlua::Result<()> {
    compat::register(lua, context)?;
    bitmap::register(lua, context)?;
    sprite::register(lua, context)?;
    tile::register(lua, context)?;
    sound::register(lua, context)?;
    let globals = lua.globals();
    for (alias, standard) in [
        ("_num", "tonumber"), ("_str", "tostring"), ("_assert", "assert"),
        ("_error", "error"), ("_getTab", "getmetatable"), ("_setTab", "setmetatable"),
        ("_getEnv", "getfenv"), ("_setEnv", "setfenv"), ("_iPairs", "ipairs"),
        ("_next", "next"), ("_rawEq", "rawequal"), ("_pCall", "pcall"),
        ("_pCallEx", "xpcall"),
    ] {
        globals.set(alias, globals.get::<Function>(standard)?)?;
    }
    // Preserve protected-call return values while making swallowed guest errors
    // visible to the embedding host. Bound logging per VM to avoid log floods.
    for (alias, standard) in [("_pCall", "pcall"), ("_pCallEx", "xpcall")] {
        let original: Function = globals.get(standard)?;
        let logged = Cell::new(0u8);
        let wrapper = lua.create_function(move |_, arguments: mlua::MultiValue| {
            let result: mlua::MultiValue = original.call(arguments)?;
            if matches!(result.front(), Some(Value::Boolean(false))) && logged.get() < 8 {
                logged.set(logged.get() + 1);
                log!("Mythroad: Lua {alias} failed: {:?}", result.get(1));
            }
            Ok(result)
        })?;
        globals.set(alias, wrapper.clone())?;
        globals.set(standard, wrapper)?;
    }
    // Read/convert under the Environment lease, but execute only after releasing
    // it: package chunks may call back into host APIs and the cancellation hook.
    for (name, execute) in [("_loadFile", false), ("_execFile", true)] {
        let context = Rc::clone(context);
        globals.set(name, lua.create_function(move |lua, filename: mlua::LuaString| {
            let filename = crate::encoding::gb_to_utf8_string(&filename.as_bytes()).into_owned();
            let function = (|| {
                let bytes = with_env(&context, |env| {
                    let data = dsm::read_current_package_file(env, &filename).map_err(mlua::Error::runtime)?;
                    convert_chunk(&data).map_err(mlua::Error::runtime)
                })?;
                lua.load(&bytes).set_name(&filename).into_function()
            })();
            if let Err(error) = &function {
                log!("Mythroad: Lua package load failed ({filename}): {error}");
            }
            if execute {
                let result = function?.call::<mlua::MultiValue>(());
                if let Err(error) = &result {
                    log!("Mythroad: Lua package execution failed ({filename}): {error}");
                }
                result
            } else {
                load_result(lua, function)
            }
        })?)?;
    }
    globals.set("loadfile", globals.get::<Function>("_loadFile")?)?;
    globals.set("dofile", globals.get::<Function>("_execFile")?)?;
    let load_buffer = lua.create_function(|lua, (data, name): (mlua::LuaString, Option<String>)| {
        let result = convert_chunk(&data.as_bytes()).map_err(mlua::Error::runtime)
            .and_then(|bytes| lua.load(&bytes).set_name(name.as_deref().unwrap_or("buffer")).into_function());
        load_result(lua, result)
    })?;
    globals.set("_loadBuf", load_buffer.clone())?;
    globals.set("_loads", load_buffer)?;
    let file_table = lua.create_table()?;
    file_table.set("close", lua.create_function(file::close)?)?;
    file_table.set(
        "open",
        create_api(lua, context, {
            let context = Rc::clone(context);
            move |lua, env, arguments| file::open(lua, env, arguments, &context)
        })?,
    )?;
    file_table.set("state", lua.create_function(file::state)?)?;
    file_table.set("readAll", create_api(lua, context, file::read_all)?)?;
    globals.set("file", file_table)?;
    let string_table: Table = globals.get("string")?;
    for (name, wide, length) in [("cstr", false, false), ("clen", false, true), ("wstr", true, false), ("wlen", true, true)] {
        string_table.set(name, lua.create_function(move |lua, text: mlua::LuaString| {
            let bytes = text.as_bytes();
            let len = if wide {
                bytes.chunks_exact(2).position(|pair| pair == [0, 0]).map_or(bytes.len(), |n| n * 2)
            } else {
                bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len())
            };
            if length { Ok(Value::Integer(len.try_into().map_err(mlua::Error::external)?)) }
            else { Ok(Value::String(lua.create_string(&bytes[..len])?)) }
        })?)?;
    }
    for (alias, standard) in [("findEx", "gmatch"), ("findex", "gmatch"), ("subEx", "gsub"), ("subex", "gsub")] {
        string_table.set(alias, string_table.get::<Function>(standard)?)?;
    }
    string_table.set("c2u", lua.create_function(|lua, text: mlua::LuaString| {
        let mut bytes: Vec<u8> = text_codepoints(&text.as_bytes(), false).into_iter().flat_map(u16::to_be_bytes).collect();
        bytes.extend_from_slice(&[0, 0]);
        lua.create_string(bytes)
    })?)?;
    string_table.set("pack", lua.create_function(string_pack::pack)?)?;
    string_table.set("unpack", lua.create_function(string_pack::unpack)?)?;
    string_table.set(
        "subV",
        create_api(lua, context, {
            let context = Rc::clone(context);
            move |_, env, value: mlua::LuaString| {
                let bytes = value.as_bytes();
                let len = u32::try_from(bytes.len()).map_err(mlua::Error::external)?;
                let ptr = context.retain_string(env, &bytes);
                Ok((ptr.to_bits() as f64, len as f64))
            }
        })?,
    )?;
    let test_com = create_api(lua, context, |_, env, (input0, input1): (u32, u32)| {
        Ok(dsm::test_com(env, 0, input0, input1))
    })?;
    globals.set("_com", test_com.clone())?;
    globals.set("TestCom", test_com)?;
    let get_info = create_api(lua, context, lua_get_sys_info)?;
    globals.set("GetSysInfo", get_info.clone())?;
    let sys = lua.create_table()?;
    sys.set("getInfo", get_info)?;
    let uptime = create_api(lua, context, |_, env, (): ()| {
        Ok(env.current_time_millis())
    })?;
    sys.set("getUptime", uptime.clone())?;
    sys.set("getuptime", uptime)?;
    globals.set("sys", sys)?;
    globals.set("_textWidth", create_api(lua, context, lua_text_width)?)?;
    globals.set("_plat", create_api(lua, context, |_, env, (code, param): (u32, Option<u32>)| {
        Ok(dsm::mr_plat(env, code, param.unwrap_or(0)))
    })?)?;
    globals.set("_platEx", create_api(lua, context, |lua, env, (code, input): (u32, mlua::LuaString)| {
        let bytes = input.as_bytes();
        let input = env.mem.alloc_and_write_cstr(&bytes);
        let output = env.mem.calloc(8).cast::<MutPtr<u8>>();
        let output_len = (output.cast::<u8>() + 4).cast::<i32>();
        let result = dsm::mr_plat_ex(env, code, input.cast_const(), bytes.len() as u32,
            output, output_len, MutPtr::null());
        let ptr: MutPtr<u8> = env.mem.read(output);
        let len: i32 = env.mem.read(output_len);
        let value = if !ptr.is_null() && len > 0 {
            lua.create_string(env.mem.bytes_at(ptr.cast_const(), len as u32))
        } else {
            lua.create_string(b"")
        };
        env.mem.free(input.cast_void());
        env.mem.free(output.cast_void());
        Ok((value?, result))
    })?)?;
    // SAFETY: lua_test_com1 follows the Lua C function calling convention and
    // accesses the current Environment only while with_lua keeps it active.
    let str_com = unsafe { lua.create_c_function(lua_test_com1) }?;
    globals.set("_strCom", str_com.clone())?;
    globals.set("TestCom1", str_com)?;

    globals.set(
        "_t",
        lua.create_function(|_, value: Value| {
            Ok(match value {
                Value::Nil => "nil",
                Value::Boolean(_) => "bool",
                Value::LightUserData(_) | Value::UserData(_) | Value::Error(_) => "obj",
                Value::Integer(_) | Value::Number(_) => "num",
                Value::String(_) => "str",
                Value::Table(_) => "tab",
                Value::Function(_) => "func",
                Value::Thread(_) => "co",
                _ => "nil",
            })
        })?,
    )?;
    let exit = create_api(lua, context, |lua, env, (): ()| {
        if let Ok(trace) = lua.traceback(Some("Lua requested _exit"), 1) {
            log!("{}", trace.to_string_lossy());
        }
        mr_exit(env);
        if env.mythroad.state.mr_state.get(&env.mem) == MrRunState::Stop as u32 {
            return Err(mlua::Error::runtime("Exiting..."));
        }
        Ok(())
    })?;
    globals.set("_exit", exit.clone())?;
    globals.set("Exit", exit)?;
    let timer_start = create_api(lua, context, {
        let context = Rc::clone(context);
        let exit_timer_logged = Cell::new(false);
        move |lua,
              env,
              (_id, interval, callback): (
            Option<Value>,
            Option<u16>,
            Option<mlua::LuaString>,
        )| {
            let mr_state = env.mythroad.state.mr_state.get(&env.mem);
            let timer_runs_while_paused =
                env.mythroad.state.mr_timer_run_without_pause.get(&env.mem) != 0;
            if mr_state != MrRunState::Run as u32
                && !(timer_runs_while_paused && mr_state == MrRunState::Pause as u32)
            {
                return Ok(());
            }

            if callback.as_ref().is_some_and(|name| {
                matches!(name.as_bytes().as_ref(), b"Exit" | b"_exit")
            }) && !exit_timer_logged.replace(true) {
                if let Ok(trace) = lua.traceback(Some("Lua registered exit timer"), 1) {
                    log!("Mythroad: exit timer interval={}ms: {}", interval.unwrap_or(0), trace.to_string_lossy());
                }
            }
            let callback = context.set_timer_callback_string(
                env,
                callback.as_ref().map(|c| c.as_bytes()).as_deref(),
            );
            env.mythroad.state.mr_timer_p.set(&mut env.mem, callback);
            mr_timer_start(env, interval.unwrap_or(0));
            Ok(())
        }
    })?;
    globals.set("_timerStart", timer_start.clone())?;
    globals.set("TimerStart", timer_start)?;
    let timer_stop = create_api(lua, context, |_, env, _id: Option<Value>| {
        mr_timer_stop(env);
        Ok(())
    })?;
    globals.set("_timerStop", timer_stop.clone())?;
    globals.set("TimerStop", timer_stop)?;

    globals.set(
        "_gc",
        lua.create_function(|lua, _threshold: Option<i32>| lua.gc_collect())?,
    )?;
    globals.set(
        "_and",
        lua.create_function(|_, (left, right): (i32, i32)| Ok(left & right))?,
    )?;
    globals.set(
        "_or",
        lua.create_function(|_, (left, right): (i32, i32)| Ok(left | right))?,
    )?;
    globals.set(
        "_xor",
        lua.create_function(|_, (left, right): (i32, i32)| Ok(left ^ right))?,
    )?;
    globals.set(
        "_not",
        lua.create_function(|_, value: i32| Ok(i32::from(value == 0)))?,
    )?;
    let get_rand = create_api(lua, context, |_, env, max: i32| {
        if max <= 0 {
            return Err(mlua::Error::runtime("GetRand: size must be positive"));
        }
        Ok(crate::libc::stdlib::rand(env) % max)
    })?;
    globals.set("_rand", get_rand.clone())?;
    globals.set("GetRand", get_rand)?;
    let modulo = lua.create_function(|_, (left, right): (i32, i32)| {
        if right == 0 {
            return Err(mlua::Error::runtime("mod: division by zero"));
        }
        // Widen first: i32::MIN % -1 otherwise panics even in release.
        Ok((i64::from(left) % i64::from(right)) as i32)
    })?;
    globals.set("_mod", modulo.clone())?;
    globals.set("mod", modulo)?;
    // Only the converter for integer Mythroad bytecode emits this helper.
    // Standard Lua source/float chunks retain their ordinary '/' semantics.
    globals.set("__mr_idiv", lua.create_function(|_, (left,right):(i32,i32)| {
        left.checked_div(right).ok_or_else(|| mlua::Error::runtime(
            "Mythroad integer division by zero or signed overflow"))
    })?)?;

    Ok(())
}

fn load_result(lua: &Lua, result: mlua::Result<Function>) -> mlua::Result<mlua::MultiValue> {
    Ok(mlua::MultiValue::from_vec(match result {
        Ok(function) => vec![Value::Function(function)],
        Err(error) => vec![Value::Nil, Value::String(lua.create_string(error.to_string())?)],
    }))
}

// Mythroad strings use GBK unless explicitly marked UCS-2 big-endian.
// Decode within the Lua string's bounds; never read a missing terminator.
fn text_codepoints(bytes: &[u8], unicode: bool) -> Vec<u16> {
    if unicode {
        bytes.chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .take_while(|&ch| ch != 0)
            .collect()
    } else {
        let bytes = bytes.split(|&byte| byte == 0).next().unwrap_or_default();
        crate::encoding::gb_to_utf8_string(bytes).encode_utf16().collect()
    }
}

fn lua_text_width(
    _: &Lua,
    env: &mut Environment,
    (text, unicode, size): (Value, Option<bool>, Option<u16>),
) -> mlua::Result<(i32, i32)> {
    let unicode = unicode.unwrap_or(false);
    let size = size.unwrap_or(font::FontSize::Medium as u16);
    let chars = match text {
        Value::String(text) => text_codepoints(&text.as_bytes(), unicode),
        Value::Integer(ch) => text_width_character(ch as u16, unicode),
        Value::Number(ch) => text_width_character(ch as u16, unicode),
        _ => return Err(mlua::Error::runtime("TextWidth expects a string or character code")),
    };
    // The original ABI accumulates string metrics in uint16 fields.
    let (mut width, mut height) = (0u16, 0u16);
    for ch in chars {
        let (w, h) = font::measure_char(env, ch, size);
        width = width.wrapping_add(w as u16);
        height = height.max(h as u16);
    }
    Ok((i32::from(width), i32::from(height)))
}

fn text_width_character(ch: u16, unicode: bool) -> Vec<u16> {
    if unicode || ch < 128 {
        vec![ch]
    } else {
        text_codepoints(&ch.to_be_bytes(), false).into_iter().take(1).collect()
    }
}

fn lua_get_sys_info(
    lua: &Lua,
    env: &mut Environment,
    font_size: Option<u16>,
) -> mlua::Result<Table> {
    let font_size = font_size.unwrap_or(font::FontSize::Medium as u16);
    let (chinese_width, chinese_height) = font::measure_char(env, 0x70b9, font_size);
    let (english_width, english_height) = font::measure_char(env, 0x0032, font_size);
    let screen_width = env.mythroad.state.mr_screen_w.get(&env.mem);
    let screen_height = env.mythroad.state.mr_screen_h.get(&env.mem);
    let pack_name = lua.create_string(
        env.mem
            .cstr_at(env.mythroad.state.pack_filename.cast_const()),
    )?;
    let user_info = MrUserInfo::default();

    let table = lua.create_table()?;
    table.set("vmver", mrp::MR_VERSION)?;
    table.set("ScreenW", screen_width)?;
    table.set("ScreenH", screen_height)?;
    table.set("scrw", screen_width)?;
    table.set("scrh", screen_height)?;
    table.set("ChineseWidth", chinese_width)?;
    table.set("ChineseHigh", chinese_height)?;
    table.set("chw", chinese_width)?;
    table.set("chh", chinese_height)?;
    table.set("EnglishWidth", english_width)?;
    table.set("EnglishHigh", english_height)?;
    table.set("ascw", english_width)?;
    table.set("asch", english_height)?;
    table.set("PackName", pack_name.clone())?;
    table.set("packname", pack_name)?;
    table.set(
        "hsman",
        lua.create_string(
            CStr::from_bytes_until_nul(&user_info.manufactory)
                .unwrap()
                .to_bytes(),
        )?,
    )?;
    table.set(
        "hstype",
        lua.create_string(
            CStr::from_bytes_until_nul(&user_info.r#type)
                .unwrap()
                .to_bytes(),
        )?,
    )?;
    table.set(
        "IMEI",
        lua.create_string(
            CStr::from_bytes_until_nul(&user_info.imei)
                .unwrap()
                .to_bytes(),
        )?,
    )?;
    table.set(
        "IMSI",
        lua.create_string(
            CStr::from_bytes_until_nul(&user_info.imsi)
                .unwrap()
                .to_bytes(),
        )?,
    )?;
    table.set("hsver", user_info.ver)?;

    Ok(table)
}

unsafe extern "C-unwind" fn lua_test_com1(state: *mut ffi::lua_State) -> c_int {
    let result = catch_unwind(AssertUnwindSafe(|| -> mlua::Result<c_int> {
        let lua = unsafe { Lua::get_or_init_from_ptr(state) };
        let context = lua
            .app_data_ref::<SharedLuaContext>()
            .ok_or_else(|| mlua::Error::runtime("Lua context is not installed"))?;
        let context = Rc::clone(&context);

        let _borrow = context.borrow_environment()?;
        let mut env = context
            .active_environment()
            .ok_or_else(|| mlua::Error::runtime("Environment is not active"))?;
        let _state_guard = unsafe { ActiveLuaStateGuard::install(&context, state) };
        // Same exclusive lease as with_env: hooks cannot alias this reference.
        let env = unsafe { env.as_mut() };
        #[cfg(feature = "embedded")]
        if let Err(end) = env.check_execution() {
            context.execution_ended.set(true);
            return Err(mlua::Error::runtime(format!("Guest execution ended: {end:?}")));
        }

        let input0 = unsafe { ffi::lua_tointeger(state, 1) } as u32;
        let (input_ptr, input_len) = if unsafe { ffi::lua_type(state, 2) } == ffi::LUA_TTABLE {
            unsafe { ffi::lua_rawgeti(state, 2, 1) };
            let ptr = MutPtr::from_bits(unsafe { ffi::lua_tointeger(state, -1) } as u32);
            unsafe { ffi::lua_pop(state, 1) };

            unsafe { ffi::lua_rawgeti(state, 2, 2) };
            let len = unsafe { ffi::lua_tointeger(state, -1) } as u32;
            unsafe { ffi::lua_pop(state, 1) };
            (ptr, len)
        } else {
            let mut len = 0usize;
            let bytes = unsafe { ffi::lua_tolstring(state, 2, &mut len) };
            if bytes.is_null() {
                return Ok(0);
            }
            let Ok(len_u32) = u32::try_from(len) else {
                return Ok(0);
            };
            let bytes = unsafe { slice::from_raw_parts(bytes.cast::<u8>(), len) };

            if matches!(input0, 2 | 800) {
                let ptr = mr_malloc(env, len_u32).cast::<u8>();
                if ptr.is_null() {
                    unsafe { ffi::lua_pushnumber(state, MrResult::Failed as i32 as f64) };
                    return Ok(1);
                }
                env.mem.bytes_at_mut(ptr, len_u32).copy_from_slice(bytes);
                (ptr, len_u32)
            } else {
                (context.retain_string(env, bytes), len_u32)
            }
        };

        dsm::test_com1(env, context.guest_handle(), input0, input_ptr, input_len)
            .map_err(|end| {
                context.execution_ended.set(true);
                mlua::Error::runtime(format!("Guest execution ended: {end:?}"))
            })
    }))
    .unwrap_or_else(|_| {
        log!("Mythroad: panic while handling _strCom");
        Ok(0)
    });
    match result {
        Ok(count) => count,
        Err(err) => {
            drop(err);
            // All Rust guards/references above have been dropped before Lua's
            // non-local error transfer; cancellation is never an ABI value.
            unsafe {
                ffi::lua_pushstring(state, b"Guest execution ended\0".as_ptr().cast());
                ffi::lua_error(state)
            }
        }
    }
}

pub(crate) fn to_mr_tonumber(
    env: &Environment,
    guest_state: u32,
    index: c_int,
    default: i32,
) -> i32 {
    let Some(state) = env
        .mythroad
        .lua
        .context
        .active_state(guest_state)
        .map(NonNull::as_ptr)
    else {
        log!("Warning: to_mr_tonumber called without active Lua state ({guest_state:#x})");
        return default;
    };
    if unsafe { ffi::lua_gettop(state) } < index.abs() {
        default
    } else {
        unsafe { ffi::lua_tointeger(state, index) as i32 }
    }
}

pub(crate) fn mr_l_optint(env: &Environment, guest_state: u32, index: c_int, default: i32) -> i32 {
    let Some(state) = env
        .mythroad
        .lua
        .context
        .active_state(guest_state)
        .map(NonNull::as_ptr)
    else {
        log!("Warning: mr_l_optint called without active Lua state ({guest_state:#x})");
        return default;
    };
    let value_type = unsafe { ffi::lua_type(state, index) };
    if value_type == ffi::LUA_TNONE || value_type == ffi::LUA_TNIL {
        default
    } else if unsafe { ffi::lua_isnumber(state, index) } != 0 {
        unsafe { ffi::lua_tointeger(state, index) as i32 }
    } else {
        default
    }
}

pub(crate) fn mr_l_optstring(
    env: &Environment,
    guest_state: u32,
    index: c_int,
    default: &[u8],
) -> Vec<u8> {
    let Some(state) = env
        .mythroad
        .lua
        .context
        .active_state(guest_state)
        .map(NonNull::as_ptr)
    else {
        log!("Warning: mr_l_optstring called without active Lua state ({guest_state:#x})");
        return default.to_vec();
    };
    let value_type = unsafe { ffi::lua_type(state, index) };
    if value_type == ffi::LUA_TNONE || value_type == ffi::LUA_TNIL {
        return default.to_vec();
    }

    let mut len = 0;
    let value = unsafe { ffi::lua_tolstring(state, index, &mut len) };
    if value.is_null() {
        default.to_vec()
    } else {
        unsafe { slice::from_raw_parts(value.cast(), len) }.to_vec()
    }
}

pub(crate) fn mrp_pushnumber(env: &Environment, guest_state: u32, value: i32) {
    let Some(state) = env
        .mythroad
        .lua
        .context
        .active_state(guest_state)
        .map(NonNull::as_ptr)
    else {
        log!("Warning: mrp_pushnumber called without active Lua state ({guest_state:#x})");
        return;
    };
    if unsafe { ffi::lua_checkstack(state, 1) } == 0 {
        log!("Warning: mrp_pushnumber failed lua_checkstack");
        return;
    }
    unsafe { ffi::lua_pushnumber(state, value as f64) };
}

pub(crate) fn mrp_pushlstring(env: &Environment, guest_state: u32, bytes: &[u8]) {
    let Some(state) = env
        .mythroad
        .lua
        .context
        .active_state(guest_state)
        .map(NonNull::as_ptr)
    else {
        log!("Warning: mrp_pushlstring called without active Lua state ({guest_state:#x})");
        return;
    };
    if unsafe { ffi::lua_checkstack(state, 1) } == 0 {
        log!("Warning: mrp_pushlstring failed lua_checkstack");
        return;
    }
    unsafe { ffi::lua_pushlstring(state, bytes.as_ptr().cast(), bytes.len()) };
}

pub(crate) fn mrp_pushnil(env: &Environment, guest_state: u32) {
    let Some(state) = env
        .mythroad
        .lua
        .context
        .active_state(guest_state)
        .map(NonNull::as_ptr)
    else {
        log!("Warning: mrp_pushnil called without active Lua state ({guest_state:#x})");
        return;
    };
    if unsafe { ffi::lua_checkstack(state, 1) } == 0 {
        log!("Warning: mrp_pushnil failed lua_checkstack");
        return;
    }
    unsafe { ffi::lua_pushnil(state) };
}

fn register_globals(env: &Environment, lua: &Lua, entry: &str) -> Result<(), String> {
    let globals = lua.globals();
    let entry = lua
        .create_string(entry.as_bytes())
        .map_err(|err| err.to_string())?;
    let parameter = lua
        .create_string(
            env.mem
                .cstr_at(env.mythroad.state.start_file_parameter.cast_const()),
        )
        .map_err(|err| err.to_string())?;

    globals
        .set("_mr_entry", entry)
        .map_err(|err| err.to_string())?;
    globals
        .set("_mr_param", parameter)
        .map_err(|err| err.to_string())
}

fn convert_chunk(mr_data: &[u8]) -> Result<Vec<u8>, String> {
    if !mr_data.starts_with(mrp::MRP_SIGNATURE.as_bytes()) {
        return Ok(mr_data.to_vec());
    }

    let settings = lunify::Settings {
        lua50: lunify::lua50::Settings {
            binary_signature: mrp::MRP_SIGNATURE,
            dialect: Dialect::Mythroad,
            ..Default::default()
        },
        ..Default::default()
    };

    let unified = lunify::unify(mr_data, &lunify::Format::default(), &settings)
        .map_err(|err| format!("failed to convert Mythroad bytecode: {err:?}"))?;
    chunk_strings::restore_unified_string_bytes(&unified)
        .map_err(|err| format!("failed to restore Mythroad bytecode strings: {err}"))
}
