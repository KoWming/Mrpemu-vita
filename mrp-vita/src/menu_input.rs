//! Entering a new menu first commits its layout without input, then waits for
//! neutral controls. A game press/touch must never activate a newly shown menu.
/// PocketJS's default activation is CIRCLE. Vita UI uses physical X to
/// confirm and O to cancel; guest game mappings stay entirely separate.
pub fn menu_buttons(buttons:u32)->u32 {
    (buttons & !(0x2000|0x4000))
        | if buttons & 0x4000 != 0 {0x2000}else{0}
        | if buttons & 0x2000 != 0 {0x4000}else{0}
}
#[derive(Default)]
pub struct MenuInputGate { visible:bool, armed:bool }
impl MenuInputGate {
    pub fn update(&mut self,visible:bool,buttons:u32,touches:usize,analog_neutral:bool)->bool {
        if !visible {self.visible=false;self.armed=false;return false;}
        if !self.visible {self.visible=true;self.armed=false;return false;}
        if !self.armed {
            if buttons==0 && touches==0 && analog_neutral {self.armed=true;}
            return false;
        }
        true
    }
    /// Also call when the native phase changes while a full-screen menu stays up.
    pub fn invalidate(&mut self) {self.visible=false;self.armed=false;}
}
#[cfg(test)] mod tests {
    use super::*;
    #[test] fn physical_cross_confirms_and_menu_select_remains_available() {
        assert_eq!(menu_buttons(0x4000),0x2000);
        assert_eq!(menu_buttons(0x2000),0x4000);
        assert_eq!(menu_buttons(1|0x10|0x8000),1|0x10|0x8000);
        assert_eq!(menu_buttons(0x2000|0x4000),0x2000|0x4000);
    }
    #[test] fn open_menu_held_touch_or_button_waits_for_release() {
        let mut gate=MenuInputGate::default();
        assert!(!gate.update(false,0x4000,1,true));
        assert!(!gate.update(true,0x4000,1,true));
        assert!(!gate.update(true,0,1,true));
        assert!(!gate.update(true,0,0,false));
        assert!(!gate.update(true,0,0,true));
        assert!(gate.update(true,0x4000,1,true));
    }
    #[test] fn fresh_layout_and_phase_changes_require_neutral_frame() {
        let mut gate=MenuInputGate::default();
        assert!(!gate.update(true,0,0,true));
        assert!(!gate.update(true,0,0,true));
        assert!(gate.update(true,0,0,true));
        gate.invalidate();
        assert!(!gate.update(true,0x4000,0,true));
        assert!(!gate.update(true,0x4000,0,true));
        assert!(!gate.update(true,0,0,true));
        assert!(gate.update(true,0x4000,0,true));
    }
}
