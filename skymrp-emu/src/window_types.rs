// Platform-independent input types shared by desktop and embedded hosts.
#[cfg(not(feature = "embedded"))]
pub use sdl2::keyboard::Keycode;

#[cfg(feature = "embedded")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keycode {
    A, C, X, V, Return, KpEnter, Escape, Backspace, Delete,
    Left, Right, Up, Down, Home, End,
}

pub type Coords = (f32, f32);

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum DeviceOrientation {
    Portrait,
    PortraitUpsideDown,
    LandscapeLeft,
    LandscapeRight,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Quit,
    AppWillEnterBackground,
    AppDidEnterForeground,
    KeyDown(MrKey),
    KeyUp(MrKey),
    TextKeyDown {
        keycode: Keycode,
        shift: bool,
        ctrl: bool,
    },
    TextInput(String),
    TextEditing {
        text: String,
        start: i32,
        length: i32,
    },
    MouseDown(Coords),
    MouseUp(Coords),
    MouseMove(Coords),
    /// Raw Mythroad `mr_event(code, param0, param1)` delivered directly to the
    /// guest (e.g., MopO ESB control `2010` and sub-module launch `2000`).
    Custom {
        code: i32,
        param0: i32,
        param1: i32,
    },
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MrKey {
    Num0 = 0,
    Num1 = 1,
    Num2 = 2,
    Num3 = 3,
    Num4 = 4,
    Num5 = 5,
    Num6 = 6,
    Num7 = 7,
    Num8 = 8,
    Num9 = 9,
    Star = 10,
    Pound = 11,
    Up = 12,
    Down = 13,
    Left = 14,
    Right = 15,
    Power = 16,
    SoftLeft = 17,
    SoftRight = 18,
    Send = 19,
    Select = 20,
    VolumeUp = 21,
    VolumeDown = 22,
    Clear = 23,
    A = 24,
    B = 25,
    Capture = 26,
    #[allow(dead_code)]
    None = 27,
}

