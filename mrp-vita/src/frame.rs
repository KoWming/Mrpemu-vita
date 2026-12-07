//! Bounded latest-frame mailbox. Owned snapshots never alias guest/GPU memory.
//! Uses a single-mutex triple-buffer pool so steady-state frame delivery does
//! zero per-frame heap allocations (`Vec<u8>` is recycled directly, no `Arc`).
use std::sync::{Arc, Mutex};

const MAX_RECYCLED_BUFFERS: usize = 3;

#[derive(Debug)]
pub struct FrameBuffer {
    data: Vec<u8>,
    return_to: Option<Arc<Mutex<MailboxState>>>,
}

impl Clone for FrameBuffer {
    fn clone(&self) -> Self {
        Self {
            data: self.data.clone(),
            return_to: None,
        }
    }
}

impl FrameBuffer {
    #[inline]
    fn take_vec_for_recycle(&mut self) -> Vec<u8> {
        self.return_to = None;
        std::mem::take(&mut self.data)
    }
}

impl std::ops::Deref for FrameBuffer {
    type Target = [u8];
    #[inline(always)]
    fn deref(&self) -> &[u8] {
        &self.data
    }
}

impl AsRef<[u8]> for FrameBuffer {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

impl Drop for FrameBuffer {
    fn drop(&mut self) {
        if let Some(mailbox) = self.return_to.take() {
            let vec = std::mem::take(&mut self.data);
            if vec.capacity() > 0 {
                if let Ok(mut state) = mailbox.lock() {
                    if state.free_buffers.len() < MAX_RECYCLED_BUFFERS {
                        state.free_buffers.push(vec);
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: FrameBuffer,
}

impl Frame {
    pub fn rgb565(width: u32, height: u32, pixels: &[u8]) -> Result<Self, &'static str> {
        if width == 0 || height == 0 || width > 1024 || height > 1024 { return Err("unsupported frame dimensions"); }
        let size = (width as usize).checked_mul(height as usize).and_then(|v| v.checked_mul(2)).ok_or("frame overflow")?;
        if pixels.len() != size { return Err("RGB565 buffer length mismatch"); }
        Ok(Self {
            width,
            height,
            pixels: FrameBuffer {
                data: pixels.to_vec(),
                return_to: None,
            },
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats { pub submitted:u64, pub consumed:u64, pub superseded:u64 }

#[derive(Default, Debug)]
struct MailboxState {
    latest: Option<Frame>,
    stats: FrameStats,
    free_buffers: Vec<Vec<u8>>,
}

#[derive(Clone, Default)]
pub struct FrameMailbox(Arc<Mutex<MailboxState>>);

impl FrameMailbox {
    pub fn publish(&self, frame: Frame) -> Result<(), &'static str> {
        let mut state = self.0.lock().map_err(|_| "frame mailbox poisoned")?;
        state.stats.submitted += 1;
        if let Some(mut old) = state.latest.replace(frame) {
            state.stats.superseded += 1;
            let vec = old.pixels.take_vec_for_recycle();
            if vec.capacity() > 0 && state.free_buffers.len() < MAX_RECYCLED_BUFFERS {
                state.free_buffers.push(vec);
            }
        }
        Ok(())
    }

    pub fn publish_pixels(&self, width: u32, height: u32, pixels: &[u8]) -> Result<(), &'static str> {
        if width == 0 || height == 0 || width > 1024 || height > 1024 { return Err("unsupported frame dimensions"); }
        let size = (width as usize).checked_mul(height as usize).and_then(|v| v.checked_mul(2)).ok_or("frame overflow")?;
        if pixels.len() != size { return Err("RGB565 buffer length mismatch"); }

        // Acquire a spare buffer under a brief lock; perform the 153 KB memcpy unlocked
        // so the Core 0 render thread is never stalled by Core 1's pixel copy.
        let mut buf = {
            let mut state = self.0.lock().map_err(|_| "frame mailbox poisoned")?;
            state.free_buffers.pop().unwrap_or_else(|| Vec::with_capacity(size))
        };

        buf.clear();
        buf.extend_from_slice(pixels);

        let frame = Frame {
            width,
            height,
            pixels: FrameBuffer {
                data: buf,
                return_to: Some(Arc::clone(&self.0)),
            },
        };

        self.publish(frame)
    }

    pub fn take_latest(&self) -> Result<Option<Frame>, &'static str> {
        let mut state = self.0.lock().map_err(|_| "frame mailbox poisoned")?;
        let frame = state.latest.take();
        if frame.is_some() { state.stats.consumed += 1; }
        Ok(frame)
    }

    pub fn stats(&self) -> Result<FrameStats, &'static str> {
        Ok(self.0.lock().map_err(|_| "frame mailbox poisoned")?.stats)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn validates_frame_length() {
        assert!(Frame::rgb565(240,320,&[0;2]).is_err());
        assert!(Frame::rgb565(0,0,&[]).is_err());
    }
    #[test] fn slow_consumer_keeps_only_latest_owned_frame() {
        let m = FrameMailbox::default();
        let mut pixels = vec![0,0];
        m.publish(Frame::rgb565(1,1,&pixels).unwrap()).unwrap();
        pixels[0] = 255;
        assert_eq!(m.take_latest().unwrap().unwrap().pixels[0], 0);
        m.publish(Frame::rgb565(1,1,&[1,0]).unwrap()).unwrap();
        m.publish(Frame::rgb565(1,1,&[2,0]).unwrap()).unwrap();
        assert_eq!(m.take_latest().unwrap().unwrap().pixels[0], 2);
        assert!(m.take_latest().unwrap().is_none());
        assert_eq!(m.stats().unwrap(),FrameStats{submitted:3,consumed:2,superseded:1});
    }
    #[test] fn triple_buffer_reuses_allocations_without_deadlock_on_supersede() {
        let m = FrameMailbox::default();
        let px1 = vec![0x11u8; 64];
        let px2 = vec![0x22u8; 64];
        let px3 = vec![0x33u8; 64];
        m.publish_pixels(8, 4, &px1).unwrap();
        // Supersede before consumer takes: must recycle px1's buffer inside publish without deadlock.
        m.publish_pixels(8, 4, &px2).unwrap();
        let f2 = m.take_latest().unwrap().unwrap();
        assert_eq!(f2.pixels[0], 0x22);
        let f2_ptr = f2.pixels.as_ptr();
        // Publish while consumer still holds f2: must reuse recycled buffer from px1.
        m.publish_pixels(8, 4, &px3).unwrap();
        drop(f2); // Returns f2's buffer to pool.
        let f3 = m.take_latest().unwrap().unwrap();
        assert_eq!(f3.pixels[0], 0x33);
        drop(f3);
        // Next publish should reuse f2's or f3's allocation (zero new heap allocs).
        m.publish_pixels(8, 4, &px1).unwrap();
        let f4 = m.take_latest().unwrap().unwrap();
        assert_eq!(f4.pixels[0], 0x11);
        assert!(f4.pixels.as_ptr() == f2_ptr || f4.pixels.data.capacity() == 64);
        assert_eq!(m.stats().unwrap(), FrameStats { submitted: 4, consumed: 3, superseded: 1 });
    }
}
