//! Interval metrics: guest submissions are not display refreshes or CPU usage.
use crate::frame::FrameStats;
use std::time::Duration;
#[derive(Default)]
pub struct RenderMetrics { presents:u64, uploads:u64, ui_us:u128, upload_us:u128, compose_us:u128, max_frame_us:u128 }
impl RenderMetrics {
    pub fn sample(&mut self, uploaded:bool, ui:Duration, upload:Duration, compose:Duration, frame:Duration) {
        self.presents+=1; self.uploads+=u64::from(uploaded);
        self.ui_us+=ui.as_micros();self.upload_us+=upload.as_micros();self.compose_us+=compose.as_micros();
        self.max_frame_us=self.max_frame_us.max(frame.as_micros());
    }
    pub fn report(&mut self, elapsed:Duration, start:FrameStats, end:FrameStats)->String {
        let seconds=elapsed.as_secs_f64().max(0.000001);
        let count=self.presents.max(1) as f64;
        let submitted=end.submitted.saturating_sub(start.submitted);
        let superseded=end.superseded.saturating_sub(start.superseded);
        let report=format!("perf window_ms={} present_fps={:.2} guest_submit_fps={:.2} upload_fps={:.2} superseded={} ui_ms_avg={:.3} upload_ms_avg={:.3} compose_wait_ms_avg={:.3} frame_ms_max={:.3}",elapsed.as_millis(),self.presents as f64/seconds,submitted as f64/seconds,self.uploads as f64/seconds,superseded,self.ui_us as f64/count/1000.0,self.upload_us as f64/self.uploads.max(1) as f64/1000.0,self.compose_us as f64/count/1000.0,self.max_frame_us as f64/1000.0);
        *self=Self::default();report
    }
}
#[cfg(test)] mod tests {
    use super::*;
    #[test] fn repeated_present_is_not_a_new_guest_frame() {
        let mut m=RenderMetrics::default();
        for i in 0..600 {m.sample(i<25,Duration::from_millis(1),Duration::ZERO,Duration::from_millis(16),Duration::from_millis(17));}
        let report=m.report(Duration::from_secs(10),FrameStats::default(),FrameStats{submitted:30,consumed:25,superseded:5});
        assert!(report.contains("present_fps=60.00 guest_submit_fps=3.00 upload_fps=2.50 superseded=5"));
        assert!(report.contains("ui_ms_avg=1.000"));
        assert!(m.report(Duration::from_secs(10),FrameStats::default(),FrameStats::default()).contains("present_fps=0.00"));
    }
}
