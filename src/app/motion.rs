//! Springs: everything that moves does so like a real thing with mass, and can change its mind on
//! the way without a jump.

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    velocity: f32,
}

/// How a spring behaves.
#[derive(Clone, Copy)]
pub struct Feel {
    /// About how many seconds it takes.
    pub time: f32,
    /// 1 stops exactly at the target; less overshoots a little.
    pub damping: f32,
}

/// Colors, highlights.
pub const QUICK: Feel = Feel {
    time: 0.22,
    damping: 1.0,
};
/// Positions and sizes.
pub const SMOOTH: Feel = Feel {
    time: 0.38,
    damping: 1.0,
};
/// The island.
pub const LIVELY: Feel = Feel {
    time: 0.46,
    damping: 0.76,
};

impl Spring {
    pub fn at(value: f32) -> Self {
        Self {
            value,
            velocity: 0.0,
        }
    }

    /// Moves on by `dt` seconds. The exact solution of the differential equation, so it is stable at
    /// every frame rate. Returns false once it has arrived.
    pub fn step(&mut self, target: f32, dt: f32, feel: Feel) -> bool {
        let omega = std::f32::consts::TAU / feel.time;
        let away = self.value - target;
        let near = 0.0004 * (1.0 + target.abs());
        if away.abs() < near && self.velocity.abs() < near * omega {
            *self = Self::at(target);
            return false;
        }
        let (x, v) = if feel.damping < 1.0 {
            let decay = feel.damping * omega;
            let swing = omega * (1.0 - feel.damping * feel.damping).sqrt();
            let b = (self.velocity + decay * away) / swing;
            let (sin, cos) = (swing * dt).sin_cos();
            let fade = (-decay * dt).exp();
            let x = fade * (away * cos + b * sin);
            (x, fade * swing * (b * cos - away * sin) - decay * x)
        } else {
            let b = self.velocity + omega * away;
            let fade = (-omega * dt).exp();
            let x = fade * (away + b * dt);
            (x, fade * b - omega * x)
        };
        self.value = target + x;
        self.velocity = v;
        true
    }
}

/// Starts fast and arrives gently; `t` from 0 to 1.
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(feel: Feel, rate: f32) -> (f32, f32, f32) {
        let mut spring = Spring::at(0.0);
        let (mut time, mut highest) = (0.0, 0.0f32);
        while spring.step(100.0, 1.0 / rate, feel) {
            highest = highest.max(spring.value);
            time += 1.0 / rate;
            assert!(time < 5.0, "never arrives");
        }
        (spring.value, highest, time)
    }

    #[test]
    fn springs_arrive_at_every_frame_rate() {
        for feel in [QUICK, SMOOTH, LIVELY] {
            for rate in [20.0, 60.0, 165.0, 500.0] {
                assert_eq!(run(feel, rate).0, 100.0);
            }
        }
        assert!(run(SMOOTH, 165.0).1 <= 100.0);
        // A little, but not like rubber.
        assert!((101.0..106.0).contains(&run(LIVELY, 165.0).1));
        assert!(run(QUICK, 165.0).2 < 0.6);
    }

    #[test]
    fn the_path_does_not_depend_on_the_frame_rate() {
        let after = |steps: u32| {
            let mut spring = Spring::at(0.0);
            for _ in 0..steps {
                spring.step(1.0, 0.2 / steps as f32, LIVELY);
            }
            spring.value
        };
        assert!((after(1) - after(33)).abs() < 1e-4);
    }
}
