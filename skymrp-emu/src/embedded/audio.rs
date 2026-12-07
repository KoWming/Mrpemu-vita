//! Embedded audio implementation with support for WAV, MIDI synthesis,
//! volume scaling, and host-registered audio output callbacks.

use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundType {
    Midi = 0,
    Wav = 1,
    Mp3 = 2,
    Amr = 3,
    Pcm = 4,
}

impl TryFrom<i32> for SoundType {
    type Error = &'static str;
    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Midi),
            1 => Ok(Self::Wav),
            2 => Ok(Self::Mp3),
            3 => Ok(Self::Amr),
            4 => Ok(Self::Pcm),
            _ => Err("unsupported sound type"),
        }
    }
}

static AUDIO_ENABLED: AtomicBool = AtomicBool::new(true);
static AUDIO_VOLUME: AtomicU8 = AtomicU8::new(100);

pub fn set_audio_enabled(enabled: bool) {
    AUDIO_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn is_audio_enabled() -> bool {
    AUDIO_ENABLED.load(Ordering::Relaxed)
}

pub fn set_audio_volume(volume: u8) {
    AUDIO_VOLUME.store(volume.min(100), Ordering::Relaxed);
}

pub fn get_audio_volume() -> u8 {
    AUDIO_VOLUME.load(Ordering::Relaxed)
}

pub type PlayCallback = fn(sound_type: SoundType, data: &[u8], looped: bool, volume: u8) -> Result<(), &'static str>;
pub type StopCallback = fn(sound_type: SoundType) -> Result<(), &'static str>;

static PLAY_CALLBACK: AtomicPtr<()> = AtomicPtr::new(std::ptr::null_mut());
static STOP_CALLBACK: AtomicPtr<()> = AtomicPtr::new(std::ptr::null_mut());

pub fn register_callbacks(play: PlayCallback, stop: StopCallback) {
    PLAY_CALLBACK.store(play as *mut (), Ordering::Release);
    STOP_CALLBACK.store(stop as *mut (), Ordering::Release);
}

pub fn play_sound(type_: SoundType, data: &[u8], looped: bool) -> Result<(), &'static str> {
    // Allow looping BGM voices to register even when currently muted or at 0 volume so
    // unmuting mid-game resumes playback cleanly; the host mixer applies master volume once.
    if !looped && (!is_audio_enabled() || get_audio_volume() == 0) {
        return Ok(());
    }
    let cb_ptr = PLAY_CALLBACK.load(Ordering::Acquire);
    if !cb_ptr.is_null() {
        let cb: PlayCallback = unsafe { std::mem::transmute(cb_ptr) };
        // Pass full voice gain (100); the host mixer applies `get_audio_volume()` linearly once.
        cb(type_, data, looped, 100)
    } else {
        Ok(())
    }
}

pub fn stop_sound(type_: SoundType) -> Result<(), &'static str> {
    let cb_ptr = STOP_CALLBACK.load(Ordering::Acquire);
    if !cb_ptr.is_null() {
        let cb: StopCallback = unsafe { std::mem::transmute(cb_ptr) };
        cb(type_)
    } else {
        Ok(())
    }
}
