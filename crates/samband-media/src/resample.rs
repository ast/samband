//! Integer-ratio sample rate conversion with a windowed-sinc low-pass.

/// Filter taps per unit of the conversion factor.
const TAPS_PER_PHASE: usize = 16;

/// Low-pass prototype at the high rate: cutoff at 90% of the low rate's
/// Nyquist frequency, Blackman window, unity DC gain.
fn design(factor: usize) -> Vec<f32> {
    let n = factor * TAPS_PER_PHASE;
    let fc = 0.45 / factor as f64;
    let mid = (n - 1) as f64 / 2.0;
    let mut taps: Vec<f64> = (0..n)
        .map(|i| {
            let x = i as f64 - mid;
            let sinc = if x == 0.0 {
                2.0 * fc
            } else {
                (2.0 * std::f64::consts::PI * fc * x).sin() / (std::f64::consts::PI * x)
            };
            let phase = 2.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64;
            sinc * (0.42 - 0.5 * phase.cos() + 0.08 * (2.0 * phase).cos())
        })
        .collect();
    let sum: f64 = taps.iter().sum();
    taps.iter_mut().for_each(|t| *t /= sum);
    taps.into_iter().map(|t| t as f32).collect()
}

fn to_i16(x: f32) -> i16 {
    x.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16
}

/// Divides the sample rate by `factor`.
pub struct Decimator {
    factor: usize,
    taps: Vec<f32>,
    history: Vec<f32>,
}

impl Decimator {
    pub fn new(factor: usize) -> Self {
        let taps = design(factor);
        Decimator { factor, history: vec![0.0; taps.len() - 1], taps }
    }

    /// `input.len()` must be a multiple of the factor.
    pub fn process(&mut self, input: &[i16]) -> Vec<i16> {
        assert_eq!(input.len() % self.factor, 0);
        if self.factor == 1 {
            return input.to_vec();
        }
        let mut buf = std::mem::take(&mut self.history);
        buf.extend(input.iter().map(|&s| f32::from(s)));
        let out = (0..input.len() / self.factor)
            .map(|k| {
                let window = &buf[k * self.factor..][..self.taps.len()];
                to_i16(window.iter().zip(&self.taps).map(|(a, b)| a * b).sum())
            })
            .collect();
        self.history = buf.split_off(buf.len() - (self.taps.len() - 1));
        out
    }
}

/// Multiplies the sample rate by `factor`.
pub struct Interpolator {
    factor: usize,
    taps: Vec<f32>,
    history: Vec<f32>,
}

impl Interpolator {
    pub fn new(factor: usize) -> Self {
        Interpolator { factor, taps: design(factor), history: vec![0.0; TAPS_PER_PHASE - 1] }
    }

    pub fn process(&mut self, input: &[i16]) -> Vec<i16> {
        if self.factor == 1 {
            return input.to_vec();
        }
        let mut buf = std::mem::take(&mut self.history);
        buf.extend(input.iter().map(|&s| f32::from(s)));
        let mut out = Vec::with_capacity(input.len() * self.factor);
        for i in 0..input.len() {
            let newest = i + TAPS_PER_PHASE - 1;
            for phase in 0..self.factor {
                let acc: f32 = (0..TAPS_PER_PHASE)
                    .map(|k| self.taps[phase + k * self.factor] * buf[newest - k])
                    .sum();
                out.push(to_i16(acc * self.factor as f32));
            }
        }
        self.history = buf.split_off(buf.len() - (TAPS_PER_PHASE - 1));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f64, rate: f64, n: usize) -> Vec<i16> {
        (0..n)
            .map(|i| (10_000.0 * (2.0 * std::f64::consts::PI * freq * i as f64 / rate).sin()) as i16)
            .collect()
    }

    fn rms(x: &[i16]) -> f64 {
        (x.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn passband_survives_round_trip_and_stopband_does_not() {
        for factor in [3usize, 6] {
            let low_rate = 48_000.0 / factor as f64;
            let mut down = Decimator::new(factor);
            let mut up = Interpolator::new(factor);

            let input = tone(1000.0, 48_000.0, 4800);
            let low = down.process(&input);
            assert_eq!(low.len(), input.len() / factor);
            let back = up.process(&low);
            assert_eq!(back.len(), input.len());
            let ratio = rms(&back[960..]) / rms(&input[960..]);
            assert!((0.95..1.05).contains(&ratio), "factor {factor}: passband gain {ratio}");

            // A tone above the low rate's Nyquist frequency must not alias through.
            let mut down = Decimator::new(factor);
            let high = tone(low_rate * 0.75, 48_000.0, 4800);
            let ratio = rms(&down.process(&high)[100..]) / rms(&high);
            assert!(ratio < 0.01, "factor {factor}: stopband leak {ratio}");
        }
    }

    #[test]
    fn chunked_processing_equals_one_shot() {
        let input = tone(700.0, 48_000.0, 960 * 4);
        let whole = Decimator::new(6).process(&input);
        let mut d = Decimator::new(6);
        let parts: Vec<i16> = input.chunks(960).flat_map(|c| d.process(c)).collect();
        assert_eq!(whole, parts);
    }
}
