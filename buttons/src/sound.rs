//! The sounds, made from scratch: every one is a push of air through a pipe. 48 kHz, one channel.
//! Nothing begins or ends at once: loudness follows a body that is pushed and coasts to rest, and the pitch slides with it.
//! No energy above 3 kHz (the small speaker turns it into a hiss), little below 700 Hz (it hardly plays that).
use std::f32::consts::PI;
pub const RATE: f32 = 48000.0;
/// Highest volume level; 0 is silence
pub const LEVELS: usize = 12;
/// `air`: share of breath against pure tone, `slide`: where the pitch comes from, `push`: seconds to full loudness
#[derive(Clone, Copy)]
pub struct Style { air: f32, slide: f32, push: f32 }
/// What the owner can choose from; the first one is the default
pub const THEMES: [(&str, &str, Style); 3] = [
    ("flute", "Flute", Style { air: 0.35, slide: 0.93, push: 0.036 }),
    ("breath", "Breath", Style { air: 1.0, slide: 0.72, push: 0.055 }),
    ("drop", "Drop", Style { air: 0.12, slide: 0.58, push: 0.030 }),
];
/// State variable filter, band output with gain 1 in the middle
#[derive(Default)]
struct Band { a: f32, b: f32 }
impl Band {
    fn step(&mut self, x: f32, hz: f32, damp: f32) -> f32 {
        let g = (PI * hz / RATE).tan();
        let v = (x - self.b - (g + damp) * self.a) / (1.0 + g * (g + damp));
        let band = g * v + self.a;
        self.a = band + g * v;
        let low = g * band + self.b;
        self.b = low + g * band;
        band * damp
    }
}
struct Sound(Vec<f32>);
impl Sound {
    fn new(seconds: f32) -> Sound { Sound(vec![0.0; (seconds * RATE) as usize]) }
    /// One push of air: the pitch goes `from` -> `to`, full loudness after `push` seconds, `over` is the octave above
    fn blow(mut self, at: f32, from: f32, to: f32, loud: f32, push: f32, air: f32, over: f32) -> Sound {
        const DAMP: f32 = 0.11;
        let (mut one, mut two, mut phase, mut seed) = (Band::default(), Band::default(), 0.0f32, 0x2545_F491u32 ^ (to * 977.0) as u32);
        for (i, s) in self.0.iter_mut().skip((at * RATE) as usize).enumerate() {
            let t = i as f32 / RATE;
            let hz = to + (from - to) * (-t / (push * 1.3)).exp();
            phase = (phase + hz / RATE) % 1.0;
            seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5;
            let noise = (seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
            let first = one.step(noise, hz, DAMP);
            // brought to the loudness of a sine
            let breath = two.step(first, hz, DAMP) * 1.7 / (PI / 2.0 * DAMP * hz / (RATE / 2.0)).sqrt();
            let tone = (2.0 * PI * phase).sin() + over * (4.0 * PI * phase).sin();
            let x = t / push;
            *s += loud * x * (1.0 - x).exp() * (tone * (1.0 - air) + breath * air);
        }
        self
    }
    /// WAV, 16 bit
    fn wav(self) -> Vec<u8> {
        let n = self.0.len();
        let tail = (0.03 * RATE) as usize;
        let data: Vec<u8> = self.0.iter().enumerate().flat_map(|(i, s)| (((s * ((n - i) as f32 / tail as f32).min(1.0)).clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
        let rate = RATE as u32;
        let mut o = Vec::with_capacity(44 + data.len());
        o.extend(b"RIFF"); o.extend((36 + data.len() as u32).to_le_bytes()); o.extend(b"WAVEfmt "); o.extend(16u32.to_le_bytes());
        o.extend(1u16.to_le_bytes()); o.extend(1u16.to_le_bytes()); o.extend(rate.to_le_bytes()); o.extend((rate * 2).to_le_bytes());
        o.extend(2u16.to_le_bytes()); o.extend(16u16.to_le_bytes()); o.extend(b"data"); o.extend((data.len() as u32).to_le_bytes()); o.extend(data);
        o
    }
}
/// Five-note scale from G4 to A6: any two neighbours sound well together
const NOTES: [f32; LEVELS] = [392.0, 440.0, 523.25, 587.33, 659.26, 783.99, 880.0, 1046.5, 1174.66, 1318.51, 1567.98, 1760.0];
pub fn all(s: Style) -> Vec<(String, Vec<u8>)> {
    let (air, p) = (s.air, s.push);
    let mut v = vec![
        // the camera opens: a breath in, two steps upwards that flow into one another
        ("open".into(), Sound::new(0.65).blow(0.0, 784.0 * s.slide, 784.0, 0.26, p, air, 0.15).blow(0.10, 784.0, 1174.7, 0.28, p * 1.5, air, 0.1).wav()),
        // and closes: out again, quieter
        ("close".into(), Sound::new(0.65).blow(0.0, 1174.7 / s.slide, 1174.7, 0.18, p, air, 0.1).blow(0.10, 1174.7, 784.0, 0.22, p * 1.5, air, 0.15).wav()),
        // the shot: two quick puffs, the shutter of a camera made of air
        ("shutter".into(), Sound::new(0.36).blow(0.0, 1900.0, 1050.0, 0.42, 0.009, air.max(0.6), 0.0).blow(0.065, 1250.0, 740.0, 0.36, 0.020, air.max(0.6), 0.0).wav()),
        // falling asleep: three steps down, slow, each softer. Waking: three steps up, quicker. The camera has only two
        ("sleep".into(), Sound::new(1.2).blow(0.0, 1318.5 / s.slide, 1318.5, 0.26, p * 1.5, air, 0.1).blow(0.28, 1318.5, 1046.5, 0.22, p * 2.0, air, 0.1).blow(0.62, 1046.5, 784.0, 0.18, p * 3.0, air, 0.2).wav()),
        ("wake".into(), Sound::new(0.8).blow(0.0, 784.0 * s.slide, 784.0, 0.24, p, air, 0.15).blow(0.13, 784.0, 1046.5, 0.28, p, air, 0.1).blow(0.26, 1046.5, 1318.5, 0.32, p * 1.5, air, 0.0).wav()),
        // the picture is ready: two clear high notes, apart and soft
        ("ready".into(), Sound::new(0.8).blow(0.0, 1318.5 * (1.0 + s.slide) / 2.0, 1318.5, 0.18, p * 0.7, air, 0.0).blow(0.18, 1760.0, 1760.0, 0.22, p * 0.8, air, 0.0).wav()),
        // no: the same low note twice
        ("refuse".into(), Sound::new(0.6).blow(0.0, 784.0, 784.0, 0.40, 0.020, air, 0.6).blow(0.22, 784.0, 784.0, 0.40, 0.020, air, 0.6).wav()),
    ];
    for (i, hz) in NOTES.iter().enumerate() {
        let low = ((800.0 - hz) / 800.0).max(0.0);
        let mut n = Sound::new(0.55).blow(0.0, hz * s.slide, *hz, 0.30 + 0.35 * low, p, air, 0.1 + 1.6 * low);
        if i + 1 == LEVELS { n = n.blow(0.13, hz * 0.98, *hz, 0.14, p, air, 0.0) } // the top: an echo says "no further"
        v.push((format!("level{:02}", i + 1), n.wav()));
    }
    v
}
