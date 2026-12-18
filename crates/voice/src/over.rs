use std::collections::VecDeque;

use crate::mic;

pub const FRAME: usize = mic::RATE as usize / 50;

pub const PREROLL: usize = FRAME * 35;

const LEAD_IN: usize = FRAME * 8;

const HP_ALPHA: f32 = 0.9443;

const LP_ALPHA: f32 = 0.5718;

const MAX_SPEECH_ZCR: f32 = 0.45;

const PLAYBACK_ACTIVE: f32 = 0.012;

const WARMUP_AEC: usize = 8;

const WARMUP_PLAYBACK: usize = 12;

const MIN_VOICE_AEC: f32 = 0.025;

const FLOOR_RATIO_AEC: f32 = 2.5;

const RESIDUAL_GUARD_AEC: f32 = 0.08;

const WINDOW_AEC: usize = 20;

const NEED_AEC: usize = 12;

const MIN_VOICE_FALLBACK: f32 = 0.05;

const FLOOR_RATIO_FALLBACK: f32 = 2.8;

const OVER_PLAYBACK_RATIO: f32 = 2.1;

const INITIAL_ECHO_GAIN: f32 = 0.25;

const MAX_ECHO_GAIN: f32 = 4.0;

const MAX_AMBIENT_FLOOR: f32 = 0.15;

const WINDOW_FALLBACK: usize = 24;

const NEED_FALLBACK: usize = 15;

const ADAPT_ACTIVE_MAX: usize = 2;

const FLOOR_FALL: f32 = 0.15;

const FLOOR_RISE: f32 = 0.02;

const GAIN_RISE: f32 = 0.15;

const GAIN_FALL: f32 = 0.005;

const _: () = assert!(FRAME > 0);
const _: () = assert!(PREROLL >= (WINDOW_FALLBACK + LEAD_IN / FRAME) * FRAME);
const _: () = assert!(NEED_AEC < WINDOW_AEC);
const _: () = assert!(NEED_FALLBACK < WINDOW_FALLBACK);
const _: () = assert!(NEED_AEC < NEED_FALLBACK);
const _: () = assert!(WINDOW_FALLBACK * 20 <= 500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    #[cfg_attr(
        not(any(target_os = "macos", test)),
        expect(
            dead_code,
            reason = "constructed on macOS by VoiceProcessingIO and in tests"
        )
    )]
    EchoCancelled,
    Fallback,
}

#[derive(Debug, Default)]
struct BandPass {
    prev_in: f32,
    hp: f32,
    lp: f32,
}

impl BandPass {
    fn step(&mut self, sample: f32) -> f32 {
        let sample = if sample.is_finite() { sample } else { 0.0 };
        self.hp = HP_ALPHA * (self.hp + sample - self.prev_in);
        self.prev_in = sample;
        self.lp += LP_ALPHA * (self.hp - self.lp);
        assert!(self.lp.is_finite());
        self.lp
    }
}

#[derive(Debug)]
pub struct PreRoll {
    samples: VecDeque<f32>,
    cap: usize,
}

impl PreRoll {
    #[must_use]
    pub fn new(cap: usize) -> Self {
        assert!(cap > 0, "a pre-roll holds at least one sample");
        Self {
            samples: VecDeque::with_capacity(cap),
            cap,
        }
    }

    pub fn push(&mut self, samples: &[f32]) {
        if samples.len() >= self.cap {
            self.samples.clear();
            self.samples.extend(&samples[samples.len() - self.cap..]);
            assert_eq!(self.samples.len(), self.cap);
            return;
        }
        let drop_count = (self.samples.len() + samples.len()).saturating_sub(self.cap);
        if drop_count > 0 {
            self.samples.drain(..drop_count);
        }
        self.samples.extend(samples);
        assert!(self.samples.len() <= self.cap);
    }

    pub fn take_recent(&mut self, count: usize) -> Vec<f32> {
        let keep = count.min(self.samples.len());
        let skip = self.samples.len() - keep;
        let kept: Vec<f32> = self.samples.drain(..).skip(skip).collect();
        assert!(self.samples.is_empty());
        assert_eq!(kept.len(), keep);
        kept
    }
}

#[derive(Debug)]
enum ModeState {
    EchoCancelled,
    Fallback {
        playback_frames: usize,
        echo_gain: f32,
    },
}

#[derive(Debug)]
pub struct Over {
    mode: ModeState,
    band: BandPass,
    sum_sq: f32,
    crossings: usize,
    prev_filtered: f32,
    frame_samples: usize,
    total_frames: usize,
    ambient_floor: Option<f32>,
    window: VecDeque<bool>,
    active_count: usize,
    triggered: bool,
}

impl Over {
    #[must_use]
    pub fn new(mode: Mode) -> Self {
        let (cap, mode) = match mode {
            Mode::EchoCancelled => (WINDOW_AEC, ModeState::EchoCancelled),
            Mode::Fallback => (
                WINDOW_FALLBACK,
                ModeState::Fallback {
                    playback_frames: 0,
                    echo_gain: INITIAL_ECHO_GAIN,
                },
            ),
        };
        Self {
            mode,
            band: BandPass::default(),
            sum_sq: 0.0,
            crossings: 0,
            prev_filtered: 0.0,
            frame_samples: 0,
            total_frames: 0,
            ambient_floor: None,
            window: VecDeque::with_capacity(cap),
            active_count: 0,
            triggered: false,
        }
    }

    pub fn hear(&mut self, samples: &[f32], playback_rms: f32) -> Option<usize> {
        if self.triggered {
            return Some(self.onset_samples(samples.len()));
        }
        let playback_rms = if playback_rms.is_finite() && playback_rms > 0.0 {
            playback_rms
        } else {
            0.0
        };
        for (index, &sample) in samples.iter().enumerate() {
            let filtered = self.band.step(sample);
            self.sum_sq += filtered * filtered;
            if self.frame_samples > 0
                && ((filtered >= 0.0 && self.prev_filtered < 0.0)
                    || (filtered < 0.0 && self.prev_filtered >= 0.0))
            {
                self.crossings += 1;
            }
            self.prev_filtered = filtered;
            self.frame_samples += 1;
            if self.frame_samples == FRAME {
                let rms = (self.sum_sq / FRAME as f32).sqrt();
                let zcr = self.crossings as f32 / FRAME as f32;
                self.sum_sq = 0.0;
                self.crossings = 0;
                self.frame_samples = 0;
                self.evaluate(rms, zcr, playback_rms);
                if self.triggered {
                    let trailing = samples.len() - (index + 1);
                    return Some(self.onset_samples(trailing));
                }
            }
        }
        assert!(self.frame_samples < FRAME);
        None
    }

    fn onset_samples(&self, trailing: usize) -> usize {
        let frames = self
            .window
            .iter()
            .position(|&active| active)
            .map_or(self.window.len(), |first| self.window.len() - first);
        let onset = frames
            .saturating_mul(FRAME)
            .saturating_add(LEAD_IN)
            .saturating_add(trailing)
            .min(PREROLL);
        assert!(onset <= PREROLL);
        onset
    }

    fn evaluate(&mut self, rms: f32, zcr: f32, playback_rms: f32) {
        assert!(rms.is_finite() && rms >= 0.0);
        assert!(zcr.is_finite() && (0.0..=1.0).contains(&zcr));
        assert!(playback_rms.is_finite() && playback_rms >= 0.0);
        let voice_like = zcr <= MAX_SPEECH_ZCR;
        let playback_active = playback_rms >= PLAYBACK_ACTIVE;
        let ambient = self.ambient_floor.unwrap_or(0.0);
        match self.mode {
            ModeState::EchoCancelled => {
                if self.total_frames < WARMUP_AEC {
                    self.seed_ambient(rms);
                    self.total_frames = self.total_frames.saturating_add(1);
                    return;
                }
                let threshold = MIN_VOICE_AEC
                    .max(ambient * FLOOR_RATIO_AEC)
                    .max(playback_rms * RESIDUAL_GUARD_AEC);
                let active = voice_like && rms >= threshold;
                self.push_window(active, WINDOW_AEC);
                if self.active_count >= NEED_AEC {
                    self.triggered = true;
                } else if !active && self.active_count <= ADAPT_ACTIVE_MAX {
                    self.adapt_ambient(rms);
                }
            }
            ModeState::Fallback {
                ref mut playback_frames,
                ref mut echo_gain,
            } => {
                if playback_active {
                    let ratio = (rms / playback_rms).clamp(0.0, MAX_ECHO_GAIN);
                    if *playback_frames < WARMUP_PLAYBACK {
                        *echo_gain = echo_gain.max(ratio);
                        *playback_frames = playback_frames.saturating_add(1);
                        self.clear_window();
                        self.total_frames = self.total_frames.saturating_add(1);
                        return;
                    }
                } else if self.total_frames < WARMUP_AEC {
                    self.seed_ambient(rms);
                    self.total_frames = self.total_frames.saturating_add(1);
                    return;
                }
                let expected_echo = if playback_active {
                    *echo_gain * playback_rms
                } else {
                    0.0
                };
                let threshold = MIN_VOICE_FALLBACK
                    .max(ambient * FLOOR_RATIO_FALLBACK)
                    .max(expected_echo * OVER_PLAYBACK_RATIO);
                let active = voice_like && rms >= threshold;
                self.push_window(active, WINDOW_FALLBACK);
                if self.active_count >= NEED_FALLBACK {
                    self.triggered = true;
                } else if !active && self.active_count <= ADAPT_ACTIVE_MAX {
                    if playback_active {
                        if let ModeState::Fallback { echo_gain, .. } = &mut self.mode {
                            let ratio = (rms / playback_rms).clamp(0.0, MAX_ECHO_GAIN);
                            let rate = if ratio > *echo_gain {
                                GAIN_RISE
                            } else {
                                GAIN_FALL
                            };
                            *echo_gain =
                                (*echo_gain + rate * (ratio - *echo_gain)).min(MAX_ECHO_GAIN);
                        }
                    } else {
                        self.adapt_ambient(rms);
                    }
                }
            }
        }
        self.total_frames = self.total_frames.saturating_add(1);
        assert!(self.active_count <= self.window.len());
    }

    fn push_window(&mut self, active: bool, cap: usize) {
        assert!(cap > 0);
        if self.window.len() == cap
            && let Some(old) = self.window.pop_front()
            && old
        {
            assert!(self.active_count > 0);
            self.active_count -= 1;
        }
        self.window.push_back(active);
        if active {
            self.active_count += 1;
        }
        assert!(self.window.len() <= cap);
        assert!(self.active_count <= self.window.len());
    }

    fn clear_window(&mut self) {
        self.window.clear();
        self.active_count = 0;
    }

    fn seed_ambient(&mut self, rms: f32) {
        self.ambient_floor = Some(match self.ambient_floor {
            Some(floor) => (floor + 0.25 * (rms - floor)).clamp(0.0, MAX_AMBIENT_FLOOR),
            None => rms.clamp(0.0, MAX_AMBIENT_FLOOR),
        });
    }

    fn adapt_ambient(&mut self, rms: f32) {
        let Some(floor) = self.ambient_floor else {
            self.seed_ambient(rms);
            return;
        };
        let rate = if rms < floor { FLOOR_FALL } else { FLOOR_RISE };
        self.ambient_floor = Some((floor + rate * (rms - floor)).clamp(0.0, MAX_AMBIENT_FLOOR));
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    use super::*;

    const RATE: f32 = mic::RATE as f32;

    fn spoken_brief(seconds: f32, pitch_hz: f32, amplitude: f32) -> Vec<f32> {
        let len = (RATE * seconds) as usize;
        let mut out = Vec::with_capacity(len);
        for index in 0..len {
            let t = index as f32 / RATE;
            let phrase_phase = t % 2.4;
            let in_pause = phrase_phase > 2.05;
            let syllable = if in_pause {
                0.0
            } else {
                let word_phase = t % 0.34;
                if word_phase > 0.28 {
                    0.08
                } else {
                    let mod_wave = 0.55 + 0.45 * (TAU * 3.8 * t).sin().abs();
                    let emphasis = 0.70 + 0.30 * (TAU * 0.7 * t).sin().abs();
                    mod_wave * emphasis
                }
            };
            let f0 = (TAU * pitch_hz * t).sin() * 0.45;
            let f1 = (TAU * (pitch_hz * 3.1) * t).sin() * 0.35;
            let f2 = (TAU * (pitch_hz * 7.2) * t).sin() * 0.20;
            out.push(amplitude * syllable * (f0 + f1 + f2));
        }
        out
    }

    fn room_echo(playback: &[f32], gain: f32, delay_ms: usize, noise_level: f32) -> Vec<f32> {
        let delay = mic::RATE as usize * delay_ms / 1000;
        let reverb_delay = delay + mic::RATE as usize * 35 / 1000;
        let mut seed: u32 = 0x51a7_3c19;
        let mut next_noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let unit = ((seed >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0;
            unit * noise_level
        };
        let mut out = Vec::with_capacity(playback.len());
        for index in 0..playback.len() {
            let direct = index.checked_sub(delay).map_or(0.0, |at| playback[at]);
            let reverb = index
                .checked_sub(reverb_delay)
                .map_or(0.0, |at| playback[at]);
            out.push(gain * (direct + 0.25 * reverb) + next_noise());
        }
        out
    }

    fn recent_playback_rms(playback: &[f32], end: usize) -> f32 {
        let window_frames = 12;
        let mut peak = 0.0f32;
        for back in 0..window_frames {
            let hi = end.saturating_sub(back * FRAME);
            let lo = hi.saturating_sub(FRAME);
            if lo == hi {
                break;
            }
            let slice = &playback[lo..hi];
            let rms = (slice.iter().map(|s| s * s).sum::<f32>() / slice.len() as f32).sqrt();
            peak = peak.max(rms);
        }
        peak
    }

    fn run_track(mode: Mode, playback: &[f32], mic: &[f32]) -> Option<usize> {
        let mut over = Over::new(mode);
        for end in (FRAME..=mic.len()).step_by(FRAME) {
            let chunk = &mic[end - FRAME..end];
            let pb = recent_playback_rms(playback, end);
            if over.hear(chunk, pb).is_some() {
                return Some(end);
            }
        }
        None
    }

    fn add_voice(mic: &mut [f32], start_sec: f32, duration_sec: f32, amplitude: f32) {
        let start = (RATE * start_sec) as usize;
        let voice = spoken_brief(duration_sec, 145.0, amplitude);
        for (offset, sample) in voice.into_iter().enumerate() {
            if let Some(slot) = mic.get_mut(start + offset) {
                *slot += sample;
            }
        }
    }

    #[test]
    fn playback_only_with_echo_cancellation_does_not_interrupt_itself() {
        let playback = spoken_brief(12.0, 190.0, 0.35);
        let mut mic = room_echo(&playback, 0.03, 55, 0.004);
        for at in 0..(mic::RATE as usize / 10) {
            mic[at] += playback[at] * 0.25;
        }
        for spike_sec in [2.5, 6.0, 9.5] {
            let start = (RATE * spike_sec) as usize;
            for offset in 0..(FRAME * 3) {
                mic[start + offset] += playback[start + offset] * 0.18;
            }
        }
        assert_eq!(run_track(Mode::EchoCancelled, &playback, &mic), None);
    }

    #[test]
    fn playback_only_without_echo_cancellation_does_not_interrupt_at_any_speaker_gain() {
        let playback = spoken_brief(12.0, 185.0, 0.30);
        for gain in [0.15, 0.40, 0.85, 1.35] {
            for delay_ms in [40, 140] {
                let mic = room_echo(&playback, gain, delay_ms, 0.005);
                assert_eq!(
                    run_track(Mode::Fallback, &playback, &mic),
                    None,
                    "gain={gain} delay_ms={delay_ms}"
                );
            }
        }
    }

    #[test]
    fn speech_interrupts_at_every_reading_speed_but_playback_alone_does_not() {
        let input = spoken_brief(5.0, 185.0, 0.25);
        for quarters in 3..=8 {
            let speed = quarters as f32 / 4.0;
            let playback = crate::voice::at_speed(&input, mic::RATE, speed);
            for (mode, gain, amplitude) in [
                (Mode::EchoCancelled, 0.03, 0.14),
                (Mode::Fallback, 0.35, 0.42),
            ] {
                let mut mic = room_echo(&playback, gain, 60, 0.004);
                assert_eq!(
                    run_track(mode, &playback, &mic),
                    None,
                    "{mode:?} at {speed}x"
                );
                add_voice(&mut mic, 1.5, 1.0, amplitude);
                let heard = run_track(mode, &playback, &mic).expect("the user interrupts");
                let onset = (RATE * 1.5) as usize;
                assert!(
                    (onset + 1..=onset + mic::RATE as usize / 2).contains(&heard),
                    "{mode:?} at {speed}x"
                );
            }
        }
    }

    #[test]
    fn speaking_over_playback_with_echo_cancellation_stops_within_half_a_second() {
        let playback = spoken_brief(8.0, 190.0, 0.35);
        let mut mic = room_echo(&playback, 0.03, 50, 0.004);
        let cut_at_sec = 3.0;
        add_voice(&mut mic, cut_at_sec, 2.0, 0.14);

        let triggered = run_track(Mode::EchoCancelled, &playback, &mic)
            .expect("speaking over echo-cancelled playback interrupts it");
        let onset = (RATE * cut_at_sec) as usize;
        assert!(triggered > onset, "triggered before voice began");
        let latency_ms = (triggered - onset) * 1000 / mic::RATE as usize;
        assert!(
            latency_ms <= 500,
            "interruption took {latency_ms}ms, expected <= 500ms"
        );
    }

    #[test]
    fn louder_sustained_voice_without_echo_cancellation_stops_within_half_a_second() {
        let playback = spoken_brief(8.0, 185.0, 0.25);
        let mut mic = room_echo(&playback, 0.35, 60, 0.005);
        let cut_at_sec = 3.0;
        add_voice(&mut mic, cut_at_sec, 2.0, 0.42);

        let triggered = run_track(Mode::Fallback, &playback, &mic)
            .expect("louder sustained voice over playback interrupts without AEC");
        let onset = (RATE * cut_at_sec) as usize;
        assert!(triggered > onset, "triggered before voice began");
        let latency_ms = (triggered - onset) * 1000 / mic::RATE as usize;
        assert!(
            latency_ms <= 500,
            "interruption took {latency_ms}ms, expected <= 500ms"
        );
    }

    #[test]
    fn quiet_or_brief_sound_leans_towards_not_interrupting() {
        let playback = spoken_brief(8.0, 185.0, 0.28);

        let mut quiet_voice = room_echo(&playback, 0.35, 60, 0.005);
        add_voice(&mut quiet_voice, 3.0, 2.0, 0.09);
        assert_eq!(
            run_track(Mode::Fallback, &playback, &quiet_voice),
            None,
            "a voice no louder than playback does not interrupt without AEC"
        );

        let mut short_cough = room_echo(&playback, 0.03, 50, 0.004);
        add_voice(&mut short_cough, 3.0, 0.14, 0.40);
        assert_eq!(
            run_track(Mode::EchoCancelled, &playback, &short_cough),
            None,
            "a brief burst does not interrupt"
        );

        let mut steady_hum = vec![0.0; mic::RATE as usize * 6];
        for (index, slot) in steady_hum.iter_mut().enumerate() {
            let t = index as f32 / RATE;
            *slot = 0.08 * (TAU * 55.0 * t).sin();
        }
        assert_eq!(
            run_track(
                Mode::EchoCancelled,
                &vec![0.0; steady_hum.len()],
                &steady_hum
            ),
            None,
            "steady low-frequency hum does not interrupt"
        );

        let steady_fan = room_echo(&vec![0.0; mic::RATE as usize * 6], 0.0, 0, 0.06);
        assert_eq!(
            run_track(
                Mode::EchoCancelled,
                &vec![0.0; steady_fan.len()],
                &steady_fan
            ),
            None,
            "steady fan noise does not interrupt"
        );

        let mut quiet_then_loud = spoken_brief(2.0, 185.0, 0.07);
        quiet_then_loud.extend(spoken_brief(6.0, 185.0, 0.38));
        let mic_quiet_then_loud = room_echo(&quiet_then_loud, 0.40, 75, 0.004);
        assert_eq!(
            run_track(Mode::Fallback, &quiet_then_loud, &mic_quiet_then_loud),
            None,
            "a sudden jump in playback volume does not interrupt"
        );
    }

    #[test]
    fn staccato_two_word_interruption_stops_within_half_a_second() {
        let playback = spoken_brief(6.0, 190.0, 0.30);
        let mut mic = room_echo(&playback, 0.03, 50, 0.004);
        let cut_at_sec = 2.0;
        add_voice(&mut mic, cut_at_sec, 0.18, 0.16);
        add_voice(&mut mic, cut_at_sec + 0.25, 0.30, 0.16);

        let triggered = run_track(Mode::EchoCancelled, &playback, &mic)
            .expect("staccato two-word speech interrupts playback");
        let onset = (RATE * cut_at_sec) as usize;
        let latency_ms = (triggered - onset) * 1000 / mic::RATE as usize;
        assert!(
            latency_ms <= 500,
            "staccato interruption took {latency_ms}ms, expected <= 500ms"
        );
    }

    #[test]
    fn preroll_keeps_the_start_of_the_interrupting_words() {
        let mut preroll = PreRoll::new(PREROLL);
        let mut over = Over::new(Mode::EchoCancelled);
        let playback = spoken_brief(4.0, 190.0, 0.30);
        let mut mic = room_echo(&playback, 0.02, 50, 0.003);
        let onset = (RATE * 2.0) as usize;
        add_voice(&mut mic, 2.0, 1.5, 0.20);

        let mut triggered = None;
        for end in (FRAME..=mic.len()).step_by(FRAME) {
            let chunk = &mic[end - FRAME..end];
            preroll.push(chunk);
            if let Some(onset_len) = over.hear(chunk, recent_playback_rms(&playback, end)) {
                triggered = Some((end, onset_len));
                break;
            }
        }
        let (triggered_at, onset_len) = triggered.expect("voice triggered cut-in");
        let kept = preroll.take_recent(onset_len);
        assert!(kept.len() >= triggered_at - onset);
        assert!(kept.len() <= PREROLL);
        assert_eq!(
            &kept[kept.len() - FRAME..],
            &mic[triggered_at - FRAME..triggered_at]
        );
    }

    #[test]
    fn large_audio_chunks_do_not_clip_preroll_lead_in() {
        let chunk_len = FRAME * 8;
        let mut preroll = PreRoll::new(PREROLL);
        let mut over = Over::new(Mode::EchoCancelled);
        let playback = spoken_brief(4.0, 190.0, 0.30);
        let mut mic = room_echo(&playback, 0.02, 50, 0.003);
        let onset = (RATE * 2.0) as usize;
        add_voice(&mut mic, 2.0, 1.5, 0.20);

        let mut triggered = None;
        for end in (chunk_len..=mic.len()).step_by(chunk_len) {
            let chunk = &mic[end - chunk_len..end];
            preroll.push(chunk);
            if let Some(onset_len) = over.hear(chunk, recent_playback_rms(&playback, end)) {
                triggered = Some((end, onset_len));
                break;
            }
        }
        let (chunk_end, onset_len) = triggered.expect("voice triggered cut-in");
        let kept = preroll.take_recent(onset_len);
        assert!(
            kept.len() >= chunk_end - onset,
            "kept {} samples, need at least {} to cover onset in large chunk",
            kept.len(),
            chunk_end - onset
        );
        assert_eq!(
            &kept[kept.len() - chunk_len..],
            &mic[chunk_end - chunk_len..chunk_end]
        );
    }

    #[test]
    fn non_finite_samples_do_not_poison_detection() {
        let playback = spoken_brief(5.0, 190.0, 0.30);
        let mut mic = room_echo(&playback, 0.02, 50, 0.003);
        mic[100] = f32::NAN;
        mic[500] = f32::INFINITY;
        mic[900] = f32::NEG_INFINITY;
        add_voice(&mut mic, 2.0, 1.5, 0.20);

        let mut over = Over::new(Mode::EchoCancelled);
        let mut triggered = false;
        for end in (FRAME..=mic.len()).step_by(FRAME) {
            let chunk = &mic[end - FRAME..end];
            let pb = if end == FRAME * 5 {
                f32::NAN
            } else {
                recent_playback_rms(&playback, end)
            };
            if over.hear(chunk, pb).is_some() {
                triggered = true;
                break;
            }
        }
        assert!(triggered, "detector recovers cleanly from non-finite audio");
    }
}
