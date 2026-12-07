//! Mythroad Lua sound API.
//!
//! `SoundSet` loads a package/disk resource into the guest sound table exactly
//! like the native `_SoundSet` export; playback is delegated to the shared sound
//! layer. Embedded builds have no audio device yet, so playing logs a failure
//! and returns no value, matching the guest-visible signature. Load failures and
//! invalid indices are reported instead of being silently treated as success.
use super::*;
use crate::mem::GuestUSize;
use crate::mythroad::{mr_free, mr_malloc, mr_play_sound, mr_stop_sound, MrSound, SOUNDMAX};

const DEFAULT_SOUND: i32 = crate::audio::SoundType::Wav as i32;

fn slot(index: i64, api: &str) -> mlua::Result<usize> {
    usize::try_from(index)
        .ok()
        .filter(|slot| *slot < SOUNDMAX as usize)
        .ok_or_else(|| mlua::Error::runtime(format!("{api}:index {index} invalid!")))
}

fn load(env: &mut Environment, index: usize, filename: &[u8], type_: i32) -> mlua::Result<()> {
    let sounds = env.mythroad.state.mr_sound;
    let slot = sounds + index as GuestUSize;
    let current: MrSound = env.mem.read(slot);
    // A failed read/allocation must never leave the freed pointer reachable.
    env.mem.write(slot, MrSound::default());
    if !current.p.is_null() {
        mr_free(env, current.p, current.buflen);
    }

    if filename.first() == Some(&b'*') {
        return Ok(());
    }

    let bytes = file::read_resource(env, filename)
        .map_err(|error| mlua::Error::runtime(format!("SoundSet {index}:{error}")))?;
    if bytes.is_empty() || bytes.len() > u32::MAX as usize {
        return Err(mlua::Error::runtime(format!("SoundSet {index}:empty resource")));
    }

    let len = bytes.len() as u32;
    let pointer = mr_malloc(env, len);
    if pointer.is_null() {
        return Err(mlua::Error::runtime(format!("SoundSet {index}:out of guest memory")));
    }
    env.mem.bytes_at_mut(pointer.cast(), len).copy_from_slice(&bytes);
    env.mem.write(slot, MrSound { p: pointer, buflen: len, type_ });
    Ok(())
}

fn sound(env: &Environment, index: usize) -> MrSound {
    env.mem.read(env.mythroad.state.mr_sound + index as GuestUSize)
}

pub(super) fn register(lua: &Lua, context: &SharedLuaContext) -> mlua::Result<()> {
    let globals = lua.globals();
    let set = create_api(lua, context, |_, env,
        (index, filename, type_): (i64, mlua::LuaString, Option<i32>)| {
        let index = slot(index, "SoundSet")?;
        load(env, index, &filename.as_bytes(), type_.unwrap_or(DEFAULT_SOUND))
    })?;
    globals.set("SoundSet", set)?;

    globals.set("SoundPlay", create_api(lua, context, |_, env, (index, loop_): (i64, Option<bool>)| {
        let index = slot(index, "SoundPlay")?;
        if env.mythroad.state.mr_state.get(&env.mem) != crate::mythroad::MrRunState::Run as u32
            || env.mythroad.state.mr_sound_on.get(&env.mem) == 0
        {
            return Ok(());
        }
        let sound = sound(env, index);
        if sound.p.is_null() || sound.buflen == 0 {
            return Ok(());
        }
        mr_play_sound(env, sound.type_, sound.p.cast::<u8>().cast_const(), sound.buflen,
            i32::from(loop_.unwrap_or(false)));
        Ok(())
    })?)?;

    globals.set("SoundStop", create_api(lua, context, |_, env, index: i64| {
        let index = slot(index, "SoundStop")?;
        let sound = sound(env, index);
        mr_stop_sound(env, sound.type_);
        Ok(())
    })?)?;

    // Background music is slot 0 with a MIDI default. It shares the same buffer.
    globals.set("BgMusicSet", create_api(lua, context, |_, env,
        (filename, type_): (mlua::LuaString, Option<i32>)| {
        load(env, 0, &filename.as_bytes(), type_.unwrap_or(0))
    })?)?;
    globals.set("BgMusicStart", create_api(lua, context, |_, env, loop_: Option<bool>| {
        if env.mythroad.state.mr_state.get(&env.mem) != crate::mythroad::MrRunState::Run as u32
            || env.mythroad.state.mr_sound_on.get(&env.mem) == 0
        {
            return Ok(());
        }
        let sound = sound(env, 0);
        if sound.p.is_null() || sound.buflen == 0 {
            return Ok(());
        }
        mr_play_sound(env, sound.type_, sound.p.cast::<u8>().cast_const(), sound.buflen,
            i32::from(loop_.unwrap_or(true)));
        Ok(())
    })?)?;
    globals.set("BgMusicStop", create_api(lua, context, |_, env, (): ()| {
        mr_stop_sound(env, sound(env, 0).type_);
        Ok(())
    })?)?;
    Ok(())
}
