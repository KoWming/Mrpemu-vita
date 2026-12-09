//! SDL-free window adapter. The host owns presentation and input collection.
use crate::{hosted::Host, options::Options};
pub use crate::window_types::*;
use std::{cell::RefCell, collections::VecDeque};

pub struct Window {
    host: Box<dyn Host>,
    events: VecDeque<Event>,
    clipboard: RefCell<String>,
    screen_size: (u32, u32),
    stopped: bool,
}

impl Window {
    pub fn hosted(host: Box<dyn Host>, options: &Options) -> Self {
        Self { host, events: VecDeque::new(), clipboard: RefCell::new(String::new()),
            screen_size: options.screen_size, stopped: false }
    }

    pub fn on_started(&mut self) { self.host.on_started(); }

    pub fn on_paused(&mut self, paused: bool) { self.host.on_paused(paused); }

    pub fn on_cpu_progress(&mut self, total_instructions: u64, total_svc: u64) {
        self.host.on_cpu_progress(total_instructions, total_svc);
    }

    pub fn host_speed_multiplier(&self) -> f32 { self.host.speed_multiplier() }
    pub fn host_heap_size_kb(&self) -> Option<usize> { self.host.heap_size_kb() }

    pub fn runtime_profiling_enabled(&self) -> bool { self.host.runtime_profiling_enabled() }
    pub fn jit_enabled(&self) -> bool { self.host.jit_enabled() }
    pub fn strict_live_clock(&self) -> bool { self.host.strict_live_clock() }
    pub fn on_jit_report(&mut self, report: &str, final_sample: bool) { self.host.on_jit_report(report, final_sample); }
    pub fn on_svc_hotspots(&mut self, summary: &str, final_sample: bool) { self.host.on_svc_hotspots(summary, final_sample); }

    pub fn on_runtime_profile(&mut self, sample: crate::RuntimeProfile) {
        self.host.on_runtime_profile(sample);
    }

    pub fn check_stop(&mut self) -> crate::abi::CallResult<()> {
        self.stopped |= self.host.should_stop();
        if self.stopped { Err(crate::abi::ExecutionEnd::Stopped) } else { Ok(()) }
    }

    pub fn refresh(&mut self, framebuffer: &[u8], width: u32, height: u32) {
        if self.check_stop().is_err() { return; }
        if (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(2))
            == Some(framebuffer.len()) {
            self.host.present_rgb565(framebuffer, width, height);
        }
    }

    pub fn poll_for_events(&mut self, _editbox_active: bool) {
        if self.check_stop().is_err() { return; }
        // Bounded to prevent an unending host input stream starving the CPU.
        for _ in 0..256 {
            if self.events.len() >= 1024 { break; }
            let Some(event) = self.host.poll_event() else { break };
            if matches!(event, Event::Quit) {
                self.stopped = true;
                if self.check_stop().is_err() { return; }
            }
            self.events.push_back(event);
            if self.check_stop().is_err() { return; }
        }
    }
    pub fn pop_event(&mut self) -> Option<Event> { self.events.pop_front() }
    pub fn has_pending_events(&self) -> bool { !self.events.is_empty() }
    pub fn wait_event(&mut self, timeout: std::time::Duration) -> Option<Event> {
        if self.check_stop().is_err() { return None; }
        if let Some(event) = self.events.pop_front() {
            return Some(event);
        }
        let start = std::time::Instant::now();
        if let Some(event) = self.host.wait_event(timeout) {
            if matches!(event, Event::Quit) {
                self.stopped = true;
                let _ = self.check_stop();
            }
            return Some(event);
        }
        let elapsed = start.elapsed();
        if elapsed < timeout {
            std::thread::sleep(timeout - elapsed);
        }
        None
    }
    pub fn push_event(&mut self, event: Event) {
        if self.events.len() < 1024 {
            self.events.push_back(event);
        }
    }
    pub fn start_text_input(&self) {}
    pub fn stop_text_input(&self) {}
    pub fn notify_text_input_started(
        &mut self,
        title: &str,
        initial: &str,
        input_type: i32,
        max_len: usize,
    ) {
        self.host.on_text_input_started(title, initial, input_type, max_len);
    }
    pub fn notify_text_input_stopped(&mut self) {
        self.host.on_text_input_stopped();
    }
    pub fn take_esb_send_packet(&mut self) -> Option<crate::hosted::EsbSendPacket> {
        self.host.take_esb_send_packet()
    }
    pub fn on_esb_state_change(&mut self, state: u8) {
        self.host.on_esb_state_change(state);
    }
    pub fn on_esb_receive_message(&mut self, mod_id: i32, data: &[u8]) {
        self.host.on_esb_receive_message(mod_id, data);
    }
    pub fn on_esb_send_result(&mut self, mod_id: i32, success: bool, seq_id: i32) {
        self.host.on_esb_send_result(mod_id, success, seq_id);
    }
    pub fn on_esb_main_ext_state_change(&mut self, state: u8) {
        self.host.on_esb_main_ext_state_change(state);
    }
    pub fn get_start_mrp_param(&mut self, ext_id: i32) -> Option<crate::hosted::StartMrpParam> {
        self.host.get_start_mrp_param(ext_id)
    }
    pub fn on_return_entry_ui(&mut self, code: i32) {
        self.host.on_return_entry_ui(code);
    }
    pub fn on_start_mrp_error(&mut self) {
        self.host.on_start_mrp_error();
    }
    pub fn set_text_input_rect(&self, _: i32, _: i32, _: u32, _: u32) {}
    pub fn clipboard_text(&self) -> Option<String> { Some(self.clipboard.borrow().clone()) }
    pub fn set_clipboard_text(&self, text: &str) { *self.clipboard.borrow_mut() = text.to_owned(); }
    pub fn set_virtual_keypad_visible(&self, _: bool) {}
    pub fn current_rotation(&self) -> DeviceOrientation { DeviceOrientation::Portrait }
    pub fn size_unrotated_unscaled(&self) -> (u32, u32) { self.screen_size }
}
