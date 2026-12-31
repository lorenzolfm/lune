use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Instant;

use lune_voice::{Recognizer, SpeechFile, SpeechLanguage, SpeechModel, TinyAsrFiles};

const EXPECTED_SAMPLE_RATE: u32 = 16_000;
const EXPECTED_CHANNELS: u16 = 1;
const FORMAT_PCM: u16 = 1;
const FORMAT_IEEE_FLOAT: u16 = 3;

struct Args {
    wav: PathBuf,
    target: Target,
}

enum Target {
    Parakeet(SpeechFile),
    TinyAsr {
        files: TinyAsrFiles,
        language: SpeechLanguage,
    },
    Both {
        parakeet: SpeechFile,
        tinyasr: TinyAsrFiles,
    },
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("error: {why}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args = parse_args(env::args_os().skip(1))?;
    match args.target {
        Target::Both { parakeet, tinyasr } => {
            let exe = env::current_exe()
                .map_err(|error| format!("cannot locate compare binary: {error}"))?;
            run_child(
                &exe,
                &args.wav,
                SpeechLanguage::En,
                &[OsStr::new("--parakeet"), parakeet.as_path().as_os_str()],
            )?;
            println!();
            run_child(
                &exe,
                &args.wav,
                SpeechLanguage::En,
                &[
                    OsStr::new("--tinyasr-model"),
                    tinyasr.asr().as_os_str(),
                    OsStr::new("--tinyasr-vad"),
                    tinyasr.vad().as_os_str(),
                ],
            )?;
            Ok(())
        }
        Target::Parakeet(file) => {
            let samples = read_wav_16k_mono(&args.wav)?;
            let model = SpeechModel::Parakeet(file);
            benchmark("parakeet", SpeechLanguage::En, &model, &samples)
        }
        Target::TinyAsr { files, language } => {
            let samples = read_wav_16k_mono(&args.wav)?;
            let model = SpeechModel::TinyAsr { files, language };
            benchmark("tinyasr", language, &model, &samples)
        }
    }
}

fn run_child(
    exe: &Path,
    wav: &Path,
    language: SpeechLanguage,
    extra: &[&OsStr],
) -> Result<(), String> {
    assert!(!extra.is_empty(), "child benchmark receives model flags");
    let status = Command::new(exe)
        .arg("--wav")
        .arg(wav)
        .arg("--lang")
        .arg(language.code())
        .args(extra)
        .status()
        .map_err(|error| format!("failed to spawn child benchmark: {error}"))?;
    if !status.success() {
        return Err(format!("child benchmark exited with {status}"));
    }
    Ok(())
}

fn benchmark(
    name: &str,
    language: SpeechLanguage,
    model: &SpeechModel,
    samples: &[f32],
) -> Result<(), String> {
    assert!(!name.is_empty(), "benchmark engine name is non-empty");
    let load_start = Instant::now();
    let mut recognizer = Recognizer::load(model)?;
    let load_elapsed = load_start.elapsed();

    let transcribe_start = Instant::now();
    let text = recognizer.transcribe(samples)?;
    let transcribe_elapsed = transcribe_start.elapsed();

    let peak_mib = peak_memory_kib().map(|kib| kib as f64 / 1024.0);
    println!("engine: {name}");
    println!("language: {}", language.code());
    println!("load: {:.1} ms", load_elapsed.as_secs_f64() * 1000.0);
    println!(
        "transcribe: {:.1} ms",
        transcribe_elapsed.as_secs_f64() * 1000.0
    );
    match peak_mib {
        Some(mib) => println!("peak_memory: {mib:.1} MiB"),
        None => println!("peak_memory: unavailable"),
    }
    println!("text: {text}");
    Ok(())
}

fn set_once<T>(slot: &mut Option<T>, flag: &str, value: T) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("duplicate argument {flag}"));
    }
    *slot = Some(value);
    Ok(())
}

fn parse_args(mut iter: impl Iterator<Item = OsString>) -> Result<Args, String> {
    let mut wav = None;
    let mut language = None;
    let mut parakeet = None;
    let mut tinyasr_model = None;
    let mut tinyasr_vad = None;

    while let Some(raw_flag) = iter.next() {
        let Some(flag) = raw_flag.to_str() else {
            return Err(format!("unknown argument {}", raw_flag.to_string_lossy()));
        };
        let next_value = |flag: &str, iter: &mut dyn Iterator<Item = OsString>| {
            iter.next()
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag {
            "--wav" => set_once(&mut wav, flag, PathBuf::from(next_value(flag, &mut iter)?))?,
            "--lang" => {
                let raw = next_value(flag, &mut iter)?;
                let code = raw.to_str().ok_or_else(|| {
                    "language must be \"en\", \"es\", \"it\" or \"pt\"".to_owned()
                })?;
                set_once(&mut language, flag, parse_language(code)?)?;
            }
            "--parakeet" => {
                set_once(
                    &mut parakeet,
                    flag,
                    PathBuf::from(next_value(flag, &mut iter)?),
                )?;
            }
            "--tinyasr-model" => {
                set_once(
                    &mut tinyasr_model,
                    flag,
                    PathBuf::from(next_value(flag, &mut iter)?),
                )?;
            }
            "--tinyasr-vad" => {
                set_once(
                    &mut tinyasr_vad,
                    flag,
                    PathBuf::from(next_value(flag, &mut iter)?),
                )?;
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }

    let wav = wav.ok_or_else(|| "missing required --wav <path>".to_owned())?;
    let language = language.unwrap_or(SpeechLanguage::En);
    let parakeet = parakeet.map(SpeechFile::new).transpose()?;
    let tinyasr = match (tinyasr_model, tinyasr_vad) {
        (Some(model), Some(vad)) => Some(TinyAsrFiles::new(model, vad)?),
        (None, None) => None,
        _ => return Err("--tinyasr-model and --tinyasr-vad must be passed together".to_owned()),
    };
    let target = match (parakeet, tinyasr) {
        (None, None) => {
            return Err(
                "pass --parakeet <path>, --tinyasr-model <path> --tinyasr-vad <path>, or both"
                    .to_owned(),
            );
        }
        (Some(_), _) if language != SpeechLanguage::En => {
            return Err("parakeet only supports language \"en\"".to_owned());
        }
        (Some(file), None) => Target::Parakeet(file),
        (None, Some(files)) => Target::TinyAsr { files, language },
        (Some(parakeet), Some(tinyasr)) => Target::Both { parakeet, tinyasr },
    };

    Ok(Args { wav, target })
}

fn parse_language(code: &str) -> Result<SpeechLanguage, String> {
    match code {
        "en" => Ok(SpeechLanguage::En),
        "es" => Ok(SpeechLanguage::Es),
        "it" => Ok(SpeechLanguage::It),
        "pt" => Ok(SpeechLanguage::Pt),
        _ => Err("language must be \"en\", \"es\", \"it\" or \"pt\"".to_owned()),
    }
}

fn read_wav_16k_mono(path: &Path) -> Result<Vec<f32>, String> {
    let bytes =
        fs::read(path).map_err(|error| format!("cannot read WAV {}: {error}", path.display()))?;
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("file is not a RIFF WAVE file".to_owned());
    }
    let mut offset = 12usize;
    let mut format: Option<(u16, u16, u32, u16)> = None;
    let mut data: Option<&[u8]> = None;

    while offset.saturating_add(8) <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let data_start = offset + 8;
        let Some(data_end) = data_start.checked_add(size) else {
            return Err("WAV chunk exceeds file length".to_owned());
        };
        if data_end > bytes.len() {
            return Err("WAV chunk exceeds file length".to_owned());
        }
        let chunk = &bytes[data_start..data_end];
        if id == b"fmt " {
            if chunk.len() < 16 {
                return Err("WAV fmt chunk is truncated".to_owned());
            }
            let audio_format = u16::from_le_bytes([chunk[0], chunk[1]]);
            let channels = u16::from_le_bytes([chunk[2], chunk[3]]);
            let sample_rate = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
            let bits_per_sample = u16::from_le_bytes([chunk[14], chunk[15]]);
            format = Some((audio_format, channels, sample_rate, bits_per_sample));
        } else if id == b"data" {
            data = Some(chunk);
        }
        let next_offset = data_end.saturating_add(size & 1);
        assert!(next_offset > offset);
        offset = next_offset;
    }

    let (audio_format, channels, sample_rate, bits_per_sample) =
        format.ok_or_else(|| "WAV is missing fmt chunk".to_owned())?;
    let data = data.ok_or_else(|| "WAV is missing data chunk".to_owned())?;
    if channels != EXPECTED_CHANNELS || sample_rate != EXPECTED_SAMPLE_RATE {
        return Err(format!(
            "WAV must be {EXPECTED_SAMPLE_RATE} Hz mono, got {sample_rate} Hz with {channels} channels"
        ));
    }
    match (audio_format, bits_per_sample) {
        (FORMAT_PCM, 16) => {
            let (chunks, remainder) = data.as_chunks::<2>();
            if !remainder.is_empty() {
                return Err("16-bit PCM WAV data has an odd byte count".to_owned());
            }
            Ok(chunks
                .iter()
                .map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32_768.0)
                .collect())
        }
        (FORMAT_IEEE_FLOAT, 32) => {
            let (chunks, remainder) = data.as_chunks::<4>();
            if !remainder.is_empty() {
                return Err("32-bit float WAV data is not 4-byte aligned".to_owned());
            }
            Ok(chunks
                .iter()
                .map(|quad| f32::from_le_bytes(*quad))
                .collect())
        }
        _ => Err(format!(
            "unsupported WAV format {audio_format} with {bits_per_sample} bits per sample"
        )),
    }
}

#[cfg(target_os = "linux")]
fn peak_memory_kib() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn peak_memory_kib() -> Option<u64> {
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()?.trim().parse().ok()
}
