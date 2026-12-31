//! Changes the speed of sound without changing its pitch.
//!
//! This is WSOLA: the sound is cut into short segments that are played closer
//! together or further apart. Each segment is shifted a little, to where its
//! wave lines up best with the previous one, and the two are cross-faded.

pub type Sample = [f32; 2];

pub struct Stretcher {
    speed: f64,
    input: Vec<Sample>,
    /// End of the previous segment, which the next one fades in over.
    tail: Vec<Sample>,
    segment: usize,
    overlap: usize,
    search: usize,
    /// Part of a sample left over when stepping through the input.
    remainder: f64,
}

impl Stretcher {
    pub fn new(rate: u32) -> Self {
        let samples = |ms: usize| rate as usize * ms / 1000;
        Self {
            speed: 1.0,
            input: Vec::new(),
            tail: Vec::new(),
            segment: samples(45),
            overlap: samples(10),
            search: samples(15),
            remainder: 0.0,
        }
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Forgets all buffered sound.
    pub fn reset(&mut self, speed: f64) {
        self.speed = speed;
        self.input.clear();
        self.tail.clear();
        self.remainder = 0.0;
    }

    /// Input samples that have not been played yet.
    pub fn pending(&self) -> usize {
        self.input.len()
    }

    pub fn process(&mut self, input: &[Sample]) -> Vec<Sample> {
        if self.speed == 1.0 {
            return input.to_vec();
        }
        self.input.extend_from_slice(input);
        let mut output = Vec::new();
        let step = (self.segment - self.overlap) as f64 * self.speed;
        let needed = (self.search + self.segment).max(step.ceil() as usize + 1);
        let mut start = 0;
        while self.input.len() - start >= needed {
            let available = &self.input[start..];
            let offset = self.best_offset(available);
            let segment = &available[offset..offset + self.segment];
            if self.tail.is_empty() {
                output.extend_from_slice(&segment[..self.overlap]);
            } else {
                output.extend(
                    self.tail
                        .iter()
                        .zip(segment)
                        .enumerate()
                        .map(|(i, (a, b))| {
                            let t = i as f32 / self.overlap as f32;
                            [a[0] * (1.0 - t) + b[0] * t, a[1] * (1.0 - t) + b[1] * t]
                        }),
                );
            }
            let body_end = self.segment - self.overlap;
            output.extend_from_slice(&segment[self.overlap..body_end]);
            self.tail = segment[body_end..].to_vec();

            let exact = step + self.remainder;
            self.remainder = exact.fract();
            start += exact as usize;
        }
        self.input.drain(..start);
        output
    }

    /// Where the input resembles the previous segment's end the most.
    fn best_offset(&self, input: &[Sample]) -> usize {
        if self.tail.is_empty() {
            return 0;
        }
        let mono = |s: &Sample| s[0] + s[1];
        let tail: Vec<f32> = self.tail.iter().map(mono).collect();
        let input: Vec<f32> = input[..self.search + self.overlap]
            .iter()
            .map(mono)
            .collect();
        let mut best = (0, f32::MIN);
        for offset in 0..self.search {
            let candidate = &input[offset..offset + self.overlap];
            let (mut dot, mut energy) = (0.0_f32, 1e-6_f32);
            for (a, b) in tail.iter().zip(candidate) {
                dot += a * b;
                energy += b * b;
            }
            let score = dot / energy.sqrt();
            if score > best.1 {
                best = (offset, score);
            }
        }
        best.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn tone(seconds: f32) -> Vec<Sample> {
        (0..(RATE as f32 * seconds) as usize)
            .map(|i| {
                let v = (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.5;
                [v, v]
            })
            .collect()
    }

    fn crossings(samples: &[Sample]) -> usize {
        samples
            .windows(2)
            .filter(|w| w[0][0] < 0.0 && w[1][0] >= 0.0)
            .count()
    }

    #[test]
    fn changes_length_but_not_pitch() {
        for speed in [0.5, 1.5, 2.0, 4.0] {
            let mut stretcher = Stretcher::new(RATE);
            stretcher.reset(speed);
            let output: Vec<Sample> = tone(4.0)
                .chunks(1024)
                .flat_map(|c| stretcher.process(c))
                .collect();
            let seconds = output.len() as f64 / f64::from(RATE);
            assert!((seconds - 4.0 / speed).abs() < 0.15, "{speed}: {seconds} s");
            let pitch = crossings(&output) as f64 / seconds;
            assert!((pitch - 440.0).abs() < 6.0, "{speed}: {pitch} Hz");
            // Bad joins would show up as clicks: jumps between samples.
            let jump = output
                .windows(2)
                .map(|w| (w[1][0] - w[0][0]).abs())
                .fold(0.0, f32::max);
            assert!(jump < 0.05, "{speed}: jump {jump}");
        }
    }

    #[test]
    fn normal_speed_is_untouched() {
        let input = tone(0.1);
        assert_eq!(Stretcher::new(RATE).process(&input), input);
    }
}
