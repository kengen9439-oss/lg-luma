//! Original, quiet TV-style cues. No external audio assets, codecs, or Apple recordings.
use crate::state::{Overlay, Page, State, Subpage, Target};
use sdl2::audio::{AudioQueue, AudioSpecDesired};
use std::{
    f32::consts::TAU,
    mem::{Discriminant, discriminant},
    path::Path,
    time::{Duration, Instant},
};

const RATE: i32 = 48_000;
const CUSTOM_SOUNDS_DIR: &str = "/media/developer/com.ecklf.luma/sounds";
const MAX_CUSTOM_SOUND_BYTES: usize = 256 * 1024;
const MAX_CUSTOM_PEAK: f32 = 0.18;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cue {
    Navigate,
    Select,
    Back,
}

/// Only deliberate input changes produce cues, never redraws or worker responses.
#[derive(PartialEq)]
pub struct Route {
    focus: Target,
    page: Page,
    section: usize,
    subpage: Option<Subpage>,
    overlay: Option<Discriminant<Overlay>>,
    moving: Option<String>,
}

impl Route {
    pub fn capture(state: &State) -> Self {
        Self {
            focus: state.focus.clone(),
            page: state.page,
            section: state.section,
            subpage: state.subpage.clone(),
            overlay: state.overlay.as_ref().map(discriminant),
            moving: state.moving.clone(),
        }
    }

    pub fn cue(&self, requested: Option<Cue>, state: &State, has_effects: bool) -> Option<Cue> {
        requested.filter(|cue| *cue == Cue::Select || *self != Self::capture(state) || has_effects)
    }
}

#[derive(Default)]
pub struct Feedback {
    device: Option<AudioQueue<f32>>,
    samples: [Vec<f32>; 3],
    samples_loaded: bool,
    failed: bool,
    last_navigation: Option<Instant>,
}

impl Feedback {
    /// Release the device when disabled/backgrounded, so other TV apps own audio.
    pub fn sync(&mut self, enabled: bool, active: bool) {
        if !enabled || !active {
            self.device = None;
            self.last_navigation = None;
        }
        if !enabled {
            self.failed = false;
        }
    }

    pub fn play(&mut self, sdl: &sdl2::Sdl, cue: Cue) {
        if self.failed {
            return;
        }
        let now = Instant::now();
        if cue == Cue::Navigate
            && self
                .last_navigation
                .is_some_and(|last| now.duration_since(last) < Duration::from_millis(65))
        {
            return;
        }
        if self.device.is_none() {
            let opened = sdl.audio().and_then(|audio| {
                audio.open_queue(
                    None,
                    &AudioSpecDesired {
                        freq: Some(RATE),
                        channels: Some(1),
                        samples: Some(512),
                    },
                )
            });
            match opened {
                Ok(device) => {
                    if !self.samples_loaded {
                        let sounds_dir = Path::new(CUSTOM_SOUNDS_DIR);
                        self.samples = [
                            load_cue_samples(sounds_dir, Cue::Navigate),
                            load_cue_samples(sounds_dir, Cue::Select),
                            load_cue_samples(sounds_dir, Cue::Back),
                        ];
                        self.samples_loaded = true;
                    }
                    device.resume();
                    self.device = Some(device);
                }
                Err(error) => {
                    eprintln!("Luma UI sounds unavailable: {error}");
                    self.failed = true;
                    return;
                }
            }
        }
        let device = self.device.as_ref().unwrap();
        // Never accumulate stale cues behind rapid repeats; at most one short cue is queued.
        device.clear();
        let index = match cue {
            Cue::Navigate => 0,
            Cue::Select => 1,
            Cue::Back => 2,
        };
        if let Err(error) = device.queue_audio(&self.samples[index]) {
            eprintln!("Luma UI sounds stopped: {error}");
            self.device = None;
            self.failed = true;
        }
        if cue == Cue::Navigate {
            self.last_navigation = Some(now);
        }
    }
}

fn cue_filename(cue: Cue) -> &'static str {
    match cue {
        Cue::Navigate => "ui_move.wav",
        Cue::Select => "ui_select.wav",
        Cue::Back => "ui_back.wav",
    }
}

fn parse_wav_pcm16_mono_48k(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.len() < 44 || bytes.len() > MAX_CUSTOM_SOUND_BYTES {
        return None;
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut offset = 12usize;
    let mut format_ok = false;
    let mut data: Option<&[u8]> = None;
    while offset < bytes.len() {
        let header_end = offset.checked_add(8)?;
        if header_end > bytes.len() {
            return None;
        }
        let id = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().ok()?) as usize;
        let payload_end = header_end.checked_add(size)?;
        if payload_end > bytes.len() {
            return None;
        }
        let payload = &bytes[header_end..payload_end];
        if id == b"fmt " {
            if size < 16 {
                return None;
            }
            let audio_format = u16::from_le_bytes(payload[0..2].try_into().ok()?);
            let channels = u16::from_le_bytes(payload[2..4].try_into().ok()?);
            let sample_rate = u32::from_le_bytes(payload[4..8].try_into().ok()?);
            let bits_per_sample = u16::from_le_bytes(payload[14..16].try_into().ok()?);
            if audio_format != 1
                || channels != 1
                || sample_rate != RATE as u32
                || bits_per_sample != 16
            {
                return None;
            }
            format_ok = true;
        } else if id == b"data" {
            if data.is_some() {
                return None;
            }
            data = Some(payload);
        }
        let padded_end = if size % 2 == 1 {
            payload_end.checked_add(1)?
        } else {
            payload_end
        };
        if padded_end > bytes.len() {
            return None;
        }
        offset = padded_end;
    }
    if !format_ok {
        return None;
    }
    let data = data?;
    if data.len() < 2 || data.len() % 2 != 0 {
        return None;
    }
    let mut samples = Vec::with_capacity(data.len() / 2);
    let mut peak = 0f32;
    for chunk in data.chunks_exact(2) {
        let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f32 / 32768.0;
        if !sample.is_finite() {
            return None;
        }
        peak = peak.max(sample.abs());
        samples.push(sample);
    }
    if samples.is_empty() || !peak.is_finite() {
        return None;
    }
    if peak > MAX_CUSTOM_PEAK {
        let scale = MAX_CUSTOM_PEAK / peak;
        for sample in &mut samples {
            *sample = (*sample * scale).clamp(-MAX_CUSTOM_PEAK, MAX_CUSTOM_PEAK);
        }
    }
    if samples
        .iter()
        .any(|sample| !sample.is_finite() || sample.abs() > MAX_CUSTOM_PEAK)
    {
        return None;
    }
    Some(samples)
}

fn load_cue_samples(sounds_dir: &Path, cue: Cue) -> Vec<f32> {
    let path = sounds_dir.join(cue_filename(cue));
    let Ok(metadata) = std::fs::metadata(&path) else {
        return synthesize(cue);
    };
    if !metadata.is_file()
        || metadata.len() < 44
        || metadata.len() > MAX_CUSTOM_SOUND_BYTES as u64
    {
        return synthesize(cue);
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return synthesize(cue);
    };
    parse_wav_pcm16_mono_48k(&bytes).unwrap_or_else(|| synthesize(cue))
}

fn synthesize(cue: Cue) -> Vec<f32> {
    let (duration, start, end) = match cue {
        Cue::Navigate => (0.045, 540., 420.),
        Cue::Select => (0.085, 660., 990.),
        Cue::Back => (0.075, 540., 330.),
    };
    let count = (duration * RATE as f32) as usize;
    (0..count)
        .map(|index| {
            let t = index as f32 / RATE as f32;
            let progress = index as f32 / (count - 1) as f32;
            let envelope = (std::f32::consts::PI * progress).sin().powi(2) * (-3. * progress).exp();
            let phase = TAU * (start * t + (end - start) * t * t / (2. * duration));
            0.12 * envelope * (phase.sin() + 0.15 * (2. * phase).sin())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Preferences;

    #[test]
    fn cues_are_short_quiet_finite_and_fade_at_both_ends() {
        for cue in [Cue::Navigate, Cue::Select, Cue::Back] {
            let samples = synthesize(cue);
            assert!(samples.len() <= RATE as usize / 10);
            assert!(
                samples
                    .iter()
                    .all(|sample| sample.is_finite() && sample.abs() < 0.14)
            );
            assert!(samples.iter().any(|sample| sample.abs() > 0.01));
            assert!(samples.first().unwrap().abs() < 0.00001);
            assert!(samples.last().unwrap().abs() < 0.00001);
        }
        assert_ne!(synthesize(Cue::Navigate), synthesize(Cue::Select));
        assert_ne!(synthesize(Cue::Select), synthesize(Cue::Back));
    }

    #[test]
    fn unchanged_navigation_and_background_updates_are_silent() {
        let mut state = State::new(Preferences::default());
        let route = Route::capture(&state);
        assert_eq!(route.cue(Some(Cue::Navigate), &state, false), None);
        assert_eq!(route.cue(Some(Cue::Back), &state, false), None);
        state.focus = Target::SettingsMenu;
        assert_eq!(
            route.cue(Some(Cue::Navigate), &state, false),
            Some(Cue::Navigate)
        );
        assert_eq!(route.cue(None, &state, true), None);
        assert_eq!(
            route.cue(Some(Cue::Select), &state, false),
            Some(Cue::Select)
        );
    }

    #[test]
    fn disabled_audio_is_lazy_and_clears_failure_for_an_explicit_retry() {
        let mut feedback = Feedback::default();
        feedback.sync(false, true);
        assert!(feedback.device.is_none());
        assert!(feedback.samples.iter().all(Vec::is_empty));
        feedback.failed = true;
        feedback.sync(true, true);
        assert!(feedback.failed);
        feedback.sync(false, true);
        assert!(!feedback.failed);
    }

    #[test]
    #[ignore = "run alone with SDL_AUDIODRIVER=dummy; opens an SDL audio device"]
    fn dummy_audio_queues_cues_and_releases_the_device() {
        let sdl = sdl2::init().unwrap();
        let mut feedback = Feedback::default();
        feedback.sync(true, true);
        feedback.play(&sdl, Cue::Select);
        assert!(!feedback.failed);
        assert!(feedback.device.is_some());
        feedback.play(&sdl, Cue::Navigate);
        let last = feedback.last_navigation;
        feedback.play(&sdl, Cue::Navigate);
        assert_eq!(
            feedback.last_navigation, last,
            "rapid navigation is throttled"
        );
        feedback.play(&sdl, Cue::Back);
        assert!(feedback.device.as_ref().unwrap().size() <= (RATE as u32 / 10) * 4);
        feedback.sync(true, false);
        assert!(feedback.device.is_none());
        feedback.play(&sdl, Cue::Select);
        assert!(feedback.device.is_some());
        feedback.sync(false, true);
        assert!(feedback.device.is_none());
    }

    #[test]
    #[ignore = "run alone with SDL_AUDIODRIVER=luma-unavailable; checks audio failure"]
    fn unavailable_audio_fails_silently_without_repeated_initialization() {
        let sdl = sdl2::init().unwrap();
        let mut feedback = Feedback::default();
        feedback.play(&sdl, Cue::Select);
        assert!(feedback.failed);
        assert!(feedback.device.is_none());
        feedback.play(&sdl, Cue::Navigate);
        assert!(feedback.failed);
        assert!(feedback.samples.iter().all(Vec::is_empty));
        feedback.sync(false, true);
        assert!(!feedback.failed);
    }

    struct TempDir {
        path: std::path::PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let count = COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "luma-feedback-{label}-{}-{count}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &std::path::Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn build_wav(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(b"WAVE");
        for (id, payload) in chunks {
            body.extend_from_slice(*id);
            body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            body.extend_from_slice(payload);
            if payload.len() % 2 == 1 {
                body.push(0);
            }
        }
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&body);
        bytes
    }

    fn fmt_chunk(format: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
        let block_align = channels * bits / 8;
        let mut payload = Vec::new();
        payload.extend_from_slice(&format.to_le_bytes());
        payload.extend_from_slice(&channels.to_le_bytes());
        payload.extend_from_slice(&rate.to_le_bytes());
        payload.extend_from_slice(&(rate * block_align as u32).to_le_bytes());
        payload.extend_from_slice(&block_align.to_le_bytes());
        payload.extend_from_slice(&bits.to_le_bytes());
        payload
    }

    fn pcm_data(samples: &[i16]) -> Vec<u8> {
        let mut data = Vec::new();
        for sample in samples {
            data.extend_from_slice(&(*sample).to_le_bytes());
        }
        data
    }

    fn valid_wav() -> Vec<u8> {
        build_wav(&[
            (b"JUNK", vec![1, 2, 3]),
            (b"LIST", b"INFOcustom".to_vec()),
            (b"fmt ", fmt_chunk(1, 1, 48_000, 16)),
            (
                b"data",
                pcm_data(&[0, 8192, -8192, i16::MAX, i16::MIN, 1234, -4321, 0]),
            ),
        ])
    }

    #[test]
    fn parses_pcm16_mono_48k_wav_with_preceding_extra_chunks_and_limits_peak() {
        let bytes = valid_wav();
        let samples = parse_wav_pcm16_mono_48k(&bytes).expect("valid wav");
        assert_eq!(samples.len(), 8);
        assert!(samples.iter().all(|sample| sample.is_finite()));
        assert!(samples.iter().any(|sample| sample.abs() > 0.01));
        let peak = samples
            .iter()
            .fold(0f32, |peak, sample| peak.max(sample.abs()));
        assert!(peak <= MAX_CUSTOM_PEAK);
        assert!(peak > 0.17);
        assert!(!Feedback::default().samples_loaded);
    }

    #[test]
    fn rejects_malformed_or_unsupported_wav_files() {
        let mut wrong_riff = valid_wav();
        wrong_riff[0..4].copy_from_slice(b"RIFX");
        assert!(parse_wav_pcm16_mono_48k(&wrong_riff).is_none());

        let mut wrong_wave = valid_wav();
        wrong_wave[8..12].copy_from_slice(b"AVI ");
        assert!(parse_wav_pcm16_mono_48k(&wrong_wave).is_none());

        let bad_cases = [
            build_wav(&[
                (b"fmt ", fmt_chunk(1, 1, 44_100, 16)),
                (b"data", pcm_data(&[100, -100])),
            ]),
            build_wav(&[
                (b"fmt ", fmt_chunk(1, 2, 48_000, 16)),
                (b"data", pcm_data(&[100, -100])),
            ]),
            build_wav(&[
                (b"fmt ", fmt_chunk(1, 1, 48_000, 8)),
                (b"data", vec![1, 2, 3, 4]),
            ]),
            build_wav(&[
                (b"fmt ", fmt_chunk(3, 1, 48_000, 16)),
                (b"data", pcm_data(&[100, -100])),
            ]),
            build_wav(&[
                (b"fmt ", fmt_chunk(1, 1, 48_000, 16)),
                (b"data", Vec::new()),
            ]),
            build_wav(&[
                (b"fmt ", fmt_chunk(1, 1, 48_000, 16)),
                (b"data", vec![1, 2, 3]),
            ]),
            build_wav(&[
                (b"fmt ", fmt_chunk(1, 1, 48_000, 16)),
                (b"data", vec![0; MAX_CUSTOM_SOUND_BYTES]),
            ]),
        ];
        for case in &bad_cases {
            assert!(parse_wav_pcm16_mono_48k(case).is_none());
        }

        let mut truncated = valid_wav();
        truncated.truncate(truncated.len() - 2);
        assert!(parse_wav_pcm16_mono_48k(&truncated).is_none());
        assert!(parse_wav_pcm16_mono_48k(&valid_wav()[..40]).is_none());
        assert!(parse_wav_pcm16_mono_48k(&vec![0; MAX_CUSTOM_SOUND_BYTES + 1]).is_none());
    }

    #[test]
    fn load_cue_samples_falls_back_to_synthesize_for_invalid_and_missing_files() {
        let temp = TempDir::new("fallback");
        let invalid = build_wav(&[
            (b"fmt ", fmt_chunk(1, 1, 44_100, 16)),
            (b"data", pcm_data(&[100, -100])),
        ]);
        assert!(parse_wav_pcm16_mono_48k(&invalid).is_none());
        std::fs::write(temp.path().join("ui_move.wav"), &invalid).unwrap();
        assert_eq!(
            load_cue_samples(temp.path(), Cue::Navigate),
            synthesize(Cue::Navigate)
        );
        assert_eq!(
            load_cue_samples(temp.path(), Cue::Select),
            synthesize(Cue::Select)
        );
        assert_eq!(
            load_cue_samples(temp.path(), Cue::Back),
            synthesize(Cue::Back)
        );

        std::fs::write(temp.path().join("ui_move.wav"), &valid_wav()[..40]).unwrap();
        assert_eq!(
            load_cue_samples(temp.path(), Cue::Navigate),
            synthesize(Cue::Navigate)
        );

        std::fs::create_dir(temp.path().join("ui_select.wav")).unwrap();
        assert_eq!(
            load_cue_samples(temp.path(), Cue::Select),
            synthesize(Cue::Select)
        );
    }

    #[test]
    fn loads_custom_move_sound_and_keeps_synthesized_fallbacks() {
        let temp = TempDir::new("integration");
        let valid = valid_wav();
        let custom = parse_wav_pcm16_mono_48k(&valid).expect("valid wav");
        let move_path = temp.path().join("ui_move.wav");
        std::fs::write(&move_path, &valid).unwrap();

        let navigate = load_cue_samples(temp.path(), Cue::Navigate);
        assert_eq!(navigate, custom);
        assert_ne!(navigate, synthesize(Cue::Navigate));
        assert_eq!(
            load_cue_samples(temp.path(), Cue::Select),
            synthesize(Cue::Select)
        );
        assert_eq!(
            load_cue_samples(temp.path(), Cue::Back),
            synthesize(Cue::Back)
        );

        std::fs::remove_file(&move_path).unwrap();
        assert!(!move_path.exists());
        assert_eq!(
            load_cue_samples(temp.path(), Cue::Navigate),
            synthesize(Cue::Navigate)
        );
    }
}


/// A pending launch is separate from short-lived notices and redraws only once a second.
pub struct Opening {
    pub id: String,
    pub title: String,
    started: Instant,
    pub seconds: u64,
}

impl Opening {
    pub fn new(id: String, title: String) -> Self {
        Self { id, title, started: Instant::now(), seconds: 0 }
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        let seconds = now.saturating_duration_since(self.started).as_secs();
        let changed = self.seconds != seconds;
        self.seconds = seconds;
        changed
    }
}

#[test]
fn opening_status_uses_monotonic_seconds_without_continuous_repaint() {
    let mut status = Opening::new("app".into(), "Example".into());
    let start = status.started;
    assert!(!status.tick(start + Duration::from_millis(999)));
    assert!(status.tick(start + Duration::from_secs(1)));
    assert!(!status.tick(start + Duration::from_millis(1800)));
    assert!(status.tick(start + Duration::from_secs(17)));
    assert_eq!(status.seconds, 17);
}
