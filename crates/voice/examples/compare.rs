use std::env;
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
    language: SpeechLanguage,
    parakeet: Option<PathBuf>,
    tinyasr_model: Option<PathBuf>,
    tinyasr_vad: Option<PathBuf>,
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
    let args = parse_args(env::args().skip(1))?;
    let has_parakeet = args.parakeet.is_some();
    let has_tinyasr = args.tinyasr_model.is_some() || args.tinyasr_vad.is_some();
    if !has_parakeet && !has_tinyasr {
        return Err(
            "pass --parakeet <path>, --tinyasr-model <path> --tinyasr-vad <path>, or both"
                .to_owned(),
        );
    }
    let tinyasr = match (args.tinyasr_model, args.tinyasr_vad) {
        (Some(model), Some(vad)) => Some(TinyAsrFiles::new(model, vad)?),
        (None, None) => None,
        _ => return Err("--tinyasr-model and --tinyasr-vad must be passed together".to_owned()),
    };
    if has_parakeet && args.language != SpeechLanguage::En {
        return Err("parakeet only supports language \"en\"".to_owned());
    }

    if let (Some(parakeet), Some(_)) = (&args.parakeet, &tinyasr) {
        let exe =
            env::current_exe().map_err(|error| format!("cannot locate compare binary: {error}"))?;
        run_child(
            &exe,
            &args.wav,
            args.language,
            &["--parakeet", &parakeet.to_string_lossy()],
        )?;
        println!();
        let raw_args: Vec<String> = env::args().skip(1).collect();
        let tinyasr_flags = tinyasr_flags_from(&raw_args)?;
        run_child(&exe, &args.wav, args.language, &tinyasr_flags)?;
        return Ok(());
    }

    let samples = read_wav_16k_mono(&args.wav)?;
    if let Some(path) = args.parakeet {
        let model = SpeechModel::Parakeet(SpeechFile::new(path)?);
        benchmark("parakeet", args.language, &model, &samples)?;
    } else if let Some(files) = tinyasr {
        let model = SpeechModel::TinyAsr {
            files,
            language: args.language,
        };
        benchmark("tinyasr", args.language, &model, &samples)?;
    }
    Ok(())
}

fn tinyasr_flags_from(raw: &[String]) -> Result<Vec<&str>, String> {
    let mut flags = Vec::new();
    let mut index = 0;
    while index < raw.len() {
        match raw[index].as_str() {
            "--tinyasr-model" | "--tinyasr-vad" => {
                let value = raw
                    .get(index + 1)
                    .ok_or_else(|| format!("missing value for {}", raw[index]))?;
                flags.push(raw[index].as_str());
                flags.push(value.as_str());
                index += 2;
            }
            _ => index += 1,
        }
    }
    Ok(flags)
}

fn run_child(
    exe: &Path,
    wav: &Path,
    language: SpeechLanguage,
    extra: &[&str],
) -> Result<(), String> {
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

fn parse_args(mut iter: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut wav = None;
    let mut language = SpeechLanguage::En;
    let mut parakeet = None;
    let mut tinyasr_model = None;
    let mut tinyasr_vad = None;

    while let Some(flag) = iter.next() {
        let next_value = |flag: &str, iter: &mut dyn Iterator<Item = String>| {
            iter.next()
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag.as_str() {
            "--wav" => wav = Some(PathBuf::from(next_value(&flag, &mut iter)?)),
            "--lang" => language = parse_language(&next_value(&flag, &mut iter)?)?,
            "--parakeet" => parakeet = Some(PathBuf::from(next_value(&flag, &mut iter)?)),
            "--tinyasr-model" => {
                tinyasr_model = Some(PathBuf::from(next_value(&flag, &mut iter)?));
            }
            "--tinyasr-vad" => tinyasr_vad = Some(PathBuf::from(next_value(&flag, &mut iter)?)),
            other => return Err(format!("unknown argument {other}")),
        }
    }

    let wav = wav.ok_or_else(|| "missing required --wav <path>".to_owned())?;
    Ok(Args {
        wav,
        language,
        parakeet,
        tinyasr_model,
        tinyasr_vad,
    })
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

    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        offset += 8;
        if offset.saturating_add(size) > bytes.len() {
            return Err("WAV chunk exceeds file length".to_owned());
        }
        let chunk = &bytes[offset..offset + size];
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
        offset += size + (size & 1);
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
