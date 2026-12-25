/// Five milliseconds of linear interpolation, independent of block boundaries.
#[derive(Clone, Copy)]
pub(crate) struct Ramp {
    current: f32,
    target: f32,
    remaining: u32,
}

impl Ramp {
    pub fn new(value: f32) -> Self {
        Self {
            current: value,
            target: value,
            remaining: 0,
        }
    }

    pub fn set(&mut self, target: f32, rate: u32) {
        if target != self.target {
            self.target = target;
            self.remaining = (rate / 200).max(1);
        }
    }

    pub fn next(&mut self) -> f32 {
        if self.remaining > 0 {
            self.current += (self.target - self.current) / self.remaining as f32;
            self.remaining -= 1;
        }
        self.current
    }
}
