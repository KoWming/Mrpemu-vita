//! Physical screen to guest coordinates; UI logical pixels are a separate space.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DisplayScaleMode {
    #[default]
    AspectFit,
    Integer1x,
    Fill,
}

#[derive(Clone, Copy, Debug)]
pub struct Viewport { pub x: f32, pub y: f32, pub width: f32, pub height: f32, guest: (u32,u32) }
impl Viewport {
    pub fn fit(screen: (u32,u32), guest: (u32,u32)) -> Result<Self, &'static str> {
        if screen.0 == 0 || screen.1 == 0 || guest.0 == 0 || guest.1 == 0 { return Err("zero viewport dimension"); }
        let scale = (screen.0 as f32 / guest.0 as f32).min(screen.1 as f32 / guest.1 as f32);
        let width = guest.0 as f32 * scale;
        let height = guest.1 as f32 * scale;
        Ok(Self { x: (screen.0 as f32-width)*0.5, y: (screen.1 as f32-height)*0.5, width, height, guest })
    }
    /// Fit inside the reserved game rectangle, shared with touch hit testing.
    pub fn fit_rect(x:f32,y:f32,width:f32,height:f32,guest:(u32,u32))->Result<Self,&'static str> {
        Self::fit_rect_mode(x, y, width, height, guest, DisplayScaleMode::AspectFit)
    }
    pub fn fit_rect_mode(x:f32,y:f32,width:f32,height:f32,guest:(u32,u32),mode:DisplayScaleMode)->Result<Self,&'static str> {
        if ![x,y,width,height].iter().all(|v|v.is_finite()) || width<=0.0 || height<=0.0 || guest.0==0 || guest.1==0 {
            return Err("invalid game rectangle");
        }
        let (w, h) = match mode {
            DisplayScaleMode::AspectFit => {
                let scale = (width / guest.0 as f32).min(height / guest.1 as f32);
                (guest.0 as f32 * scale, guest.1 as f32 * scale)
            }
            DisplayScaleMode::Integer1x => (guest.0 as f32, guest.1 as f32),
            DisplayScaleMode::Fill => (width, height),
        };
        Ok(Self{x:x+(width-w)*0.5,y:y+(height-h)*0.5,width:w,height:h,guest})
    }
    pub fn to_guest(&self, x: f32, y: f32) -> Option<(u32,u32)> {
        if !x.is_finite() || !y.is_finite() || x < self.x || y < self.y || x >= self.x+self.width || y >= self.y+self.height { return None; }
        Some((((x-self.x)*self.guest.0 as f32/self.width) as u32, ((y-self.y)*self.guest.1 as f32/self.height) as u32))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn reserved_rect_fits_portrait_and_landscape_without_covering_controls() {
        let v=Viewport::fit_rect(276.0,0.0,408.0,544.0,(240,320)).unwrap();
        assert_eq!((v.x,v.y,v.width,v.height),(276.0,0.0,408.0,544.0));
        let landscape=Viewport::fit_rect(276.0,0.0,408.0,544.0,(320,240)).unwrap();
        assert_eq!((landscape.x,landscape.y,landscape.width,landscape.height),(276.0,119.0,408.0,306.0));
        assert_eq!(landscape.to_guest(480.0,272.0),Some((160,120)));
        assert_eq!(landscape.to_guest(480.0,118.0),None);
        assert!(Viewport::fit_rect(0.0,0.0,f32::NAN,20.0,(240,320)).is_err());
    }
    #[test] fn portrait_fit_rejects_letterbox() {
        let v = Viewport::fit((960,544),(240,320)).unwrap();
        assert!((v.width-408.0).abs()<0.01);
        assert_eq!(v.to_guest(480.0,272.0),Some((120,160)));
        assert_eq!(v.to_guest(0.0,0.0),None);
        assert_eq!(v.to_guest(v.x+v.width,272.0),None);
        assert_eq!(v.to_guest(f32::NAN,0.0),None);
    }
    #[test] fn fill_mode_stretches_to_reserved_rect() {
        let v = Viewport::fit_rect_mode(276.0, 0.0, 408.0, 544.0, (320, 240), DisplayScaleMode::Fill).unwrap();
        assert_eq!((v.x, v.y, v.width, v.height), (276.0, 0.0, 408.0, 544.0));
        assert_eq!(v.to_guest(480.0, 272.0), Some((160, 120)));
    }
}
