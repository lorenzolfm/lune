use std::env;
use std::num::{NonZeroU64, NonZeroUsize};

pub const RUNS_SHORT_PER_SEED: NonZeroUsize =
    NonZeroUsize::new(512).expect("short fuzz runs is non-zero");

pub const RUNS_LONG_DEFAULT: NonZeroUsize =
    NonZeroUsize::new(50_000).expect("long fuzz runs is non-zero");

pub const FUZZ_BYTES_MAX: usize = 4096;

pub const WIRE_DEPTH_MAX: usize = 8;

pub const WIRE_FIELDS_MAX: usize = 256;

const VARINT_BYTES_MAX: usize = 10;

const RANDOM_WIRE_FIELDS_MAX: usize = 14;

const RANDOM_WIRE_FRAMES_MAX: usize = 32;

const RANDOM_WIRE_NESTED_BYTES_MAX: usize = 128;

const RANDOM_WIRE_LITERAL_BYTES_MAX: usize = 64;

const MUTATE_EDITS_MAX: usize = 6;

const MUTATE_WIRE_EDITS_MAX: usize = 4;

const MUTATE_REMOVE_BYTES_MAX: usize = 16;

const MUTATE_REPEAT_COUNT_MAX: usize = 64;

const MUTATE_FIELD_REPEATS_MAX: usize = 32;

const SEED_GUARD_HEX_BYTES_MAX: usize = 256;

const _: () = assert!(FUZZ_BYTES_MAX <= crate::RPC_MESSAGE_BYTES_MAX);
const _: () = assert!(RUNS_LONG_DEFAULT.get() >= RUNS_SHORT_PER_SEED.get());
const _: () = assert!(WIRE_DEPTH_MAX > 0);
const _: () = assert!(WIRE_FIELDS_MAX > 0);
const _: () = assert!(VARINT_BYTES_MAX == 10);
const _: () = assert!(RANDOM_WIRE_FIELDS_MAX > 0);
const _: () = assert!(RANDOM_WIRE_FRAMES_MAX > 0);

const INTERESTING_BYTES: [u8; 16] = [
    0x00, 0x01, 0x08, 0x0a, 0x10, 0x12, 0x18, 0x1a, 0x20, 0x22, 0x28, 0x2a, 0x7f, 0x80, 0xfe, 0xff,
];

const SPECIAL_INSERT_BYTES: [u8; 8] = [0x00, 0x1b, b'\r', b'\n', b'/', 0xe2, 0x80, 0xae];

#[derive(Clone, Copy)]
pub struct WireProfile<'a> {
    interesting_varints: &'a [u64],
    payload_sample: &'a [u8],
    fields_per_level_max: usize,
}

impl<'a> WireProfile<'a> {
    #[must_use]
    pub const fn try_new(
        interesting_varints: &'a [u64],
        payload_sample: &'a [u8],
        fields_per_level_max: usize,
    ) -> Option<Self> {
        if interesting_varints.is_empty()
            || fields_per_level_max == 0
            || fields_per_level_max > RANDOM_WIRE_FIELDS_MAX
        {
            return None;
        }
        Some(Self {
            interesting_varints,
            payload_sample,
            fields_per_level_max,
        })
    }
}

pub struct Rng(u64);

struct RandomWireFrame {
    out: Vec<u8>,
    bytes_max: usize,
    fields_remaining: usize,
}

enum WireValue {
    Varint(u64),
    Fixed64([u8; 8]),
    Bytes(Vec<u8>),
    Fixed32([u8; 4]),
}

impl WireValue {
    const fn wire_type(&self) -> u64 {
        match self {
            WireValue::Varint(_) => 0,
            WireValue::Fixed64(_) => 1,
            WireValue::Bytes(_) => 2,
            WireValue::Fixed32(_) => 5,
        }
    }
}

struct WireField {
    number: NonZeroU64,
    value: WireValue,
}

impl WireField {
    const fn tag(&self) -> u64 {
        (self.number.get() << 3) | self.value.wire_type()
    }
}

impl Rng {
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    pub fn next_u8(&mut self) -> u8 {
        self.next_u64() as u8
    }

    pub fn next_usize(&mut self, bound: usize) -> usize {
        assert!(bound > 0);
        let value = (self.next_u64() % (bound as u64)) as usize;
        assert!(value < bound);
        value
    }

    pub fn random_bytes(&mut self, bytes_max: usize) -> Vec<u8> {
        assert!(bytes_max <= FUZZ_BYTES_MAX);
        let len = self.next_usize(bytes_max + 1);
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.next_u8());
        }
        assert_eq!(out.len(), len);
        assert!(out.len() <= bytes_max);
        out
    }

    fn should_nest(
        &mut self,
        stack_depth: usize,
        depth_max: usize,
        frames_opened: usize,
        room: usize,
    ) -> bool {
        assert!(depth_max <= WIRE_DEPTH_MAX);
        assert!(frames_opened <= RANDOM_WIRE_FRAMES_MAX);
        if stack_depth > depth_max {
            return false;
        }
        if frames_opened >= RANDOM_WIRE_FRAMES_MAX {
            return false;
        }
        if room == 0 {
            return false;
        }
        self.next_usize(2) == 0
    }

    pub fn random_wire(
        &mut self,
        bytes_max: usize,
        depth_max: usize,
        profile: WireProfile<'_>,
    ) -> Vec<u8> {
        assert!(bytes_max <= FUZZ_BYTES_MAX);
        assert!(depth_max <= WIRE_DEPTH_MAX);

        let mut stack = Vec::with_capacity(depth_max + 1);
        stack.push(RandomWireFrame {
            out: Vec::new(),
            bytes_max,
            fields_remaining: self.next_usize(profile.fields_per_level_max),
        });
        let mut frames_opened: usize = 1;
        let steps_max = RANDOM_WIRE_FRAMES_MAX * (RANDOM_WIRE_FIELDS_MAX + 1);

        for _ in 0..steps_max {
            assert!(!stack.is_empty());
            assert!(stack.len() <= depth_max + 1);
            let frame_done = {
                let top = stack.last().expect("stack is non-empty");
                top.fields_remaining == 0 || top.out.len() >= top.bytes_max
            };
            if frame_done {
                let mut finished = stack.pop().expect("stack is non-empty");
                finished.out.truncate(finished.bytes_max);
                if let Some(parent) = stack.last_mut() {
                    encode_varint(&mut parent.out, finished.out.len() as u64);
                    parent.out.extend_from_slice(&finished.out);
                    continue;
                }
                assert!(finished.out.len() <= bytes_max);
                return finished.out;
            }

            let field_number = (self.next_usize(12) + 1) as u64;
            let wire_type = match self.next_usize(4) {
                0 => 0u64,
                1 => 2u64,
                2 => 5u64,
                _ => 1u64,
            };
            let stack_depth = stack.len();
            let top = stack.last_mut().expect("stack is non-empty");
            top.fields_remaining -= 1;
            encode_varint(&mut top.out, (field_number << 3) | wire_type);

            match wire_type {
                0 => {
                    let value = if self.next_usize(3) == 0 {
                        let pick = self.next_usize(profile.interesting_varints.len());
                        profile.interesting_varints[pick]
                    } else {
                        self.next_u64()
                    };
                    encode_varint(&mut top.out, value);
                }
                1 => top.out.extend_from_slice(&self.next_u64().to_le_bytes()),
                5 => top
                    .out
                    .extend_from_slice(&(self.next_u64() as u32).to_le_bytes()),
                _ => {
                    let room = top
                        .bytes_max
                        .saturating_sub(top.out.len())
                        .saturating_sub(4);
                    if self.should_nest(stack_depth, depth_max, frames_opened, room) {
                        frames_opened += 1;
                        let child_bytes_max = room.min(RANDOM_WIRE_NESTED_BYTES_MAX);
                        let child_fields = self.next_usize(profile.fields_per_level_max);
                        stack.push(RandomWireFrame {
                            out: Vec::new(),
                            bytes_max: child_bytes_max,
                            fields_remaining: child_fields,
                        });
                    } else {
                        let chunk = if self.next_usize(3) == 0 {
                            profile.payload_sample.to_vec()
                        } else {
                            self.random_bytes(room.min(RANDOM_WIRE_LITERAL_BYTES_MAX))
                        };
                        encode_varint(&mut top.out, chunk.len() as u64);
                        top.out.extend_from_slice(&chunk);
                    }
                }
            }
        }
        unreachable!("bounded random wire generation completes within steps_max");
    }

    pub fn mutate(
        &mut self,
        corpus: &[Vec<u8>],
        bytes_max: usize,
        profile: WireProfile<'_>,
    ) -> Vec<u8> {
        assert_ne!(corpus.len(), 0);
        assert!(bytes_max <= FUZZ_BYTES_MAX);

        let mut data = corpus[self.next_usize(corpus.len())].clone();
        let edits = self.next_usize(MUTATE_EDITS_MAX) + 1;
        for _ in 0..edits {
            match self.next_usize(8) {
                0 if !data.is_empty() => {
                    let index = self.next_usize(data.len());
                    data[index] ^= 1u8 << self.next_usize(8);
                }
                1 if !data.is_empty() => {
                    let index = self.next_usize(data.len());
                    data[index] = if self.next_usize(2) == 0 {
                        INTERESTING_BYTES[self.next_usize(INTERESTING_BYTES.len())]
                    } else {
                        self.next_u8()
                    };
                }
                2 => {
                    let mut varint = Vec::with_capacity(VARINT_BYTES_MAX);
                    let pick = self.next_usize(profile.interesting_varints.len());
                    encode_varint(&mut varint, profile.interesting_varints[pick]);
                    let at = self.next_usize(data.len() + 1);
                    let drop_len = varint.len().min(data.len() - at);
                    data.splice(at..at + drop_len, varint);
                }
                3 if !data.is_empty() => {
                    let new_len = self.next_usize(data.len());
                    data.truncate(new_len);
                }
                4 if !data.is_empty() => {
                    let start = self.next_usize(data.len());
                    let remove_max = (data.len() - start).min(MUTATE_REMOVE_BYTES_MAX);
                    let remove = self.next_usize(remove_max) + 1;
                    data.drain(start..start + remove);
                }
                5 => {
                    let at = self.next_usize(data.len() + 1);
                    let insert = if self.next_usize(2) == 0 {
                        vec![SPECIAL_INSERT_BYTES[self.next_usize(SPECIAL_INSERT_BYTES.len())]]
                    } else {
                        self.random_bytes(8)
                    };
                    data.splice(at..at, insert);
                }
                6 if !data.is_empty() => {
                    let start = self.next_usize(data.len());
                    let end =
                        (start + self.next_usize(MUTATE_REMOVE_BYTES_MAX) + 1).min(data.len());
                    let piece = data[start..end].to_vec();
                    let repeats = self.next_usize(MUTATE_REPEAT_COUNT_MAX) + 2;
                    for _ in 0..repeats {
                        if data.len() + piece.len() > bytes_max {
                            break;
                        }
                        data.extend_from_slice(&piece);
                    }
                }
                _ => {
                    let other = &corpus[self.next_usize(corpus.len())];
                    if !other.is_empty() {
                        let start = self.next_usize(other.len());
                        let end =
                            (start + self.next_usize(other.len() - start) + 1).min(other.len());
                        let at = self.next_usize(data.len() + 1);
                        data.splice(at..at, other[start..end].iter().copied());
                    }
                }
            }
            if data.len() > bytes_max {
                data.truncate(bytes_max);
            }
        }
        assert!(data.len() <= bytes_max);
        data
    }

    pub fn mutate_wire(
        &mut self,
        corpus: &[Vec<u8>],
        bytes_max: usize,
        profile: WireProfile<'_>,
    ) -> Vec<u8> {
        assert_ne!(corpus.len(), 0);
        assert!(bytes_max <= FUZZ_BYTES_MAX);

        let seed = &corpus[self.next_usize(corpus.len())];
        if seed.len() > FUZZ_BYTES_MAX {
            return self.mutate(corpus, bytes_max, profile);
        }
        let Some(mut fields) = decode_wire(seed) else {
            return self.mutate(corpus, bytes_max, profile);
        };
        let edits = self.next_usize(MUTATE_WIRE_EDITS_MAX) + 1;
        for _ in 0..edits {
            mutate_wire_fields(self, &mut fields, bytes_max, WIRE_DEPTH_MAX, profile);
        }
        let encoded = encode_wire(&fields, bytes_max);
        assert!(encoded.len() <= bytes_max);
        encoded
    }
}

pub fn encode_varint(out: &mut Vec<u8>, mut value: u64) {
    let before = out.len();
    for _ in 0..VARINT_BYTES_MAX {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            assert!(out.len() > before);
            assert!(out.len() - before <= VARINT_BYTES_MAX);
            return;
        }
        out.push(byte | 0x80);
    }
    unreachable!("u64 varint always fits in VARINT_BYTES_MAX bytes");
}

fn read_varint(bytes: &[u8], offset: &mut usize) -> Option<u64> {
    assert!(*offset <= bytes.len());
    let start = *offset;
    let mut result = 0u64;
    for step in 0..VARINT_BYTES_MAX {
        if *offset >= bytes.len() {
            return None;
        }
        let byte = bytes[*offset];
        *offset += 1;
        let shift = (step * 7) as u32;
        result |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            assert!(*offset > start);
            assert!(*offset - start <= VARINT_BYTES_MAX);
            return Some(result);
        }
    }
    None
}

fn decode_wire(bytes: &[u8]) -> Option<Vec<WireField>> {
    assert!(bytes.len() <= FUZZ_BYTES_MAX);
    let mut offset = 0;
    let mut fields = Vec::new();
    for _ in 0..WIRE_FIELDS_MAX {
        if offset >= bytes.len() {
            break;
        }
        let tag = read_varint(bytes, &mut offset)?;
        let number = NonZeroU64::new(tag >> 3)?;
        let value = match tag & 7 {
            0 => WireValue::Varint(read_varint(bytes, &mut offset)?),
            1 => {
                let end = offset.checked_add(8)?;
                let chunk: [u8; 8] = bytes.get(offset..end)?.try_into().ok()?;
                offset = end;
                WireValue::Fixed64(chunk)
            }
            2 => {
                let len = usize::try_from(read_varint(bytes, &mut offset)?).ok()?;
                let end = offset.checked_add(len)?;
                let chunk = bytes.get(offset..end)?.to_vec();
                offset = end;
                WireValue::Bytes(chunk)
            }
            5 => {
                let end = offset.checked_add(4)?;
                let chunk: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
                offset = end;
                WireValue::Fixed32(chunk)
            }
            _ => return None,
        };
        fields.push(WireField { number, value });
    }
    if offset < bytes.len() {
        return None;
    }
    assert_eq!(offset, bytes.len());
    assert!(fields.len() <= WIRE_FIELDS_MAX);
    Some(fields)
}

fn encode_wire(fields: &[WireField], bytes_max: usize) -> Vec<u8> {
    assert!(fields.len() <= WIRE_FIELDS_MAX);
    assert!(bytes_max <= FUZZ_BYTES_MAX);
    let mut out = Vec::new();
    for field in fields {
        let before = out.len();
        encode_varint(&mut out, field.tag());
        match &field.value {
            WireValue::Varint(value) => encode_varint(&mut out, *value),
            WireValue::Fixed64(bytes) => out.extend_from_slice(bytes),
            WireValue::Bytes(bytes) => {
                encode_varint(&mut out, bytes.len() as u64);
                out.extend_from_slice(bytes);
            }
            WireValue::Fixed32(bytes) => out.extend_from_slice(bytes),
        }
        if out.len() > bytes_max {
            out.truncate(before);
            break;
        }
    }
    assert!(out.len() <= bytes_max);
    out
}

fn mutate_wire_level(rng: &mut Rng, fields: &mut Vec<WireField>, profile: WireProfile<'_>) {
    assert!(!fields.is_empty());
    assert!(fields.len() <= WIRE_FIELDS_MAX);
    let index = rng.next_usize(fields.len());
    match rng.next_usize(7) {
        0..=2 => match &mut fields[index].value {
            WireValue::Varint(value) => {
                *value = match rng.next_usize(4) {
                    0 | 1 => {
                        let pick = rng.next_usize(profile.interesting_varints.len());
                        profile.interesting_varints[pick]
                    }
                    2 => *value ^ (1u64 << rng.next_usize(64)),
                    _ => value.wrapping_add(1),
                };
            }
            WireValue::Bytes(payload) => match rng.next_usize(4) {
                0 => payload.clear(),
                1 => payload.push(0x00),
                2 => payload.extend_from_slice(b"\x1b[2J\r\n\xe2\x80\xae"),
                _ => *payload = rng.random_bytes(32),
            },
            WireValue::Fixed64(bytes) => {
                bytes[rng.next_usize(8)] ^= 1u8 << rng.next_usize(8);
            }
            WireValue::Fixed32(bytes) => {
                bytes[rng.next_usize(4)] ^= 1u8 << rng.next_usize(8);
            }
        },
        3 => {
            let repeats = rng.next_usize(MUTATE_FIELD_REPEATS_MAX) + 1;
            for _ in 0..repeats {
                if fields.len() >= WIRE_FIELDS_MAX {
                    break;
                }
                let cloned = match &fields[index].value {
                    WireValue::Varint(value) => WireValue::Varint(*value),
                    WireValue::Fixed64(bytes) => WireValue::Fixed64(*bytes),
                    WireValue::Bytes(bytes) => WireValue::Bytes(bytes.clone()),
                    WireValue::Fixed32(bytes) => WireValue::Fixed32(*bytes),
                };
                fields.push(WireField {
                    number: fields[index].number,
                    value: cloned,
                });
            }
        }
        4 => {
            fields.remove(index);
        }
        5 => {
            let number = NonZeroU64::new((rng.next_usize(12) + 1) as u64)
                .expect("mutated field number is non-zero");
            fields[index].number = number;
        }
        _ => {
            if fields.len() < WIRE_FIELDS_MAX {
                let number = NonZeroU64::new((rng.next_usize(12) + 1) as u64)
                    .expect("inserted field number is non-zero");
                let pick = rng.next_usize(profile.interesting_varints.len());
                fields.push(WireField {
                    number,
                    value: WireValue::Varint(profile.interesting_varints[pick]),
                });
            }
        }
    }
    assert!(fields.len() <= WIRE_FIELDS_MAX);
}

fn mutate_wire_fields(
    rng: &mut Rng,
    fields: &mut Vec<WireField>,
    bytes_max: usize,
    depth_max: usize,
    profile: WireProfile<'_>,
) {
    assert!(bytes_max <= FUZZ_BYTES_MAX);
    assert!(depth_max <= WIRE_DEPTH_MAX);
    assert!(fields.len() <= WIRE_FIELDS_MAX);
    if fields.is_empty() {
        return;
    }

    let mut ancestors: Vec<(Vec<WireField>, usize)> = Vec::with_capacity(depth_max);
    let mut current = std::mem::take(fields);

    for _ in 0..depth_max {
        assert!(!current.is_empty());
        if rng.next_usize(4) == 0 {
            break;
        }
        let index = rng.next_usize(current.len());
        let WireValue::Bytes(payload) = &current[index].value else {
            break;
        };
        if payload.len() > FUZZ_BYTES_MAX {
            break;
        }
        let Some(nested) = decode_wire(payload) else {
            break;
        };
        if nested.is_empty() {
            break;
        }
        ancestors.push((current, index));
        current = nested;
    }

    assert!(ancestors.len() <= depth_max);
    mutate_wire_level(rng, &mut current, profile);

    for _ in 0..depth_max {
        let Some((mut parent, parent_index)) = ancestors.pop() else {
            break;
        };
        let encoded = encode_wire(&current, bytes_max);
        assert!(encoded.len() <= bytes_max);
        parent[parent_index].value = WireValue::Bytes(encoded);
        current = parent;
    }

    assert!(ancestors.is_empty());
    assert!(current.len() <= WIRE_FIELDS_MAX);
    *fields = current;
}

fn format_hex_prefix(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let count = bytes.len().min(SEED_GUARD_HEX_BYTES_MAX);
    let mut hex = String::with_capacity(count * 2);
    for &byte in &bytes[..count] {
        hex.push(char::from(HEX[usize::from(byte >> 4)]));
        hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    assert_eq!(hex.len(), count * 2);
    assert!(hex.len() <= SEED_GUARD_HEX_BYTES_MAX * 2);
    hex
}

pub struct SeedGuard<'a> {
    pub suite: &'static str,
    pub seed: u64,
    pub iteration: usize,
    pub target: &'static str,
    pub bytes: &'a [u8],
}

impl Drop for SeedGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let hex = format_hex_prefix(self.bytes);
            eprintln!(
                "{} wire fuzz failed: LUNE_FUZZ_SEED=0x{:016x} iteration={} target={} len={} hex={}",
                self.suite,
                self.seed,
                self.iteration,
                self.target,
                self.bytes.len(),
                hex,
            );
        }
    }
}

pub fn env_u64(name: &str, default: u64) -> Result<u64, String> {
    assert_ne!(name, "");
    let Ok(raw) = env::var(name) else {
        return Ok(default);
    };
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
            .map_err(|error| format!("{name}={raw:?} is not a hex u64: {error}"))
    } else {
        trimmed
            .parse::<u64>()
            .map_err(|error| format!("{name}={raw:?} is not a u64: {error}"))
    }
}

pub fn env_nonzero_usize(name: &str, default: NonZeroUsize) -> Result<NonZeroUsize, String> {
    let raw = env_u64(name, default.get() as u64)?;
    let value = usize::try_from(raw)
        .map_err(|error| format!("{name}={raw} does not fit usize: {error}"))?;
    NonZeroUsize::new(value).ok_or_else(|| format!("{name} must be at least 1"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_VARINTS: [u64; 5] = [0, 1, 127, 128, u64::MAX];

    const SAMPLE_PROFILE: WireProfile<'static> =
        WireProfile::try_new(&SAMPLE_VARINTS, b"/tmp\0", 12).expect("sample profile is valid");

    #[test]
    fn wire_profile_rejects_empty_varints_and_out_of_range_field_limits() {
        assert!(WireProfile::try_new(&[], b"x", 1).is_none());
        assert!(WireProfile::try_new(&SAMPLE_VARINTS, b"x", 0).is_none());
        assert!(WireProfile::try_new(&SAMPLE_VARINTS, b"x", RANDOM_WIRE_FIELDS_MAX + 1).is_none());
        assert!(WireProfile::try_new(&SAMPLE_VARINTS, b"", RANDOM_WIRE_FIELDS_MAX).is_some());
    }

    #[test]
    fn varint_round_trips_edge_values() {
        for value in [0, 1, 127, 128, 16_384, u64::from(u32::MAX), u64::MAX] {
            let mut bytes = Vec::new();
            encode_varint(&mut bytes, value);
            let mut offset = 0;
            assert_eq!(read_varint(&bytes, &mut offset), Some(value));
            assert_eq!(offset, bytes.len());
        }
    }

    #[test]
    fn wire_generation_and_mutation_stay_within_bounds() {
        let mut rng = Rng::new(0x1015_cafe_babe_0001);
        let mut corpus = Vec::new();
        for _ in 0..32 {
            let generated = rng.random_wire(512, WIRE_DEPTH_MAX, SAMPLE_PROFILE);
            assert!(generated.len() <= 512);
            corpus.push(generated);
        }
        for _ in 0..64 {
            let mutated = rng.mutate(&corpus, FUZZ_BYTES_MAX, SAMPLE_PROFILE);
            assert!(mutated.len() <= FUZZ_BYTES_MAX);
            let wire_mutated = rng.mutate_wire(&corpus, FUZZ_BYTES_MAX, SAMPLE_PROFILE);
            assert!(wire_mutated.len() <= FUZZ_BYTES_MAX);
        }
    }

    #[test]
    fn decode_wire_rejects_excess_fields() {
        let mut bytes = Vec::new();
        for _ in 0..=WIRE_FIELDS_MAX {
            bytes.extend_from_slice(&[0x08, 0x01]);
        }
        assert!(bytes.len() <= FUZZ_BYTES_MAX);
        assert!(decode_wire(&bytes).is_none());
    }

    #[test]
    fn format_hex_prefix_encodes_and_caps_output() {
        assert_eq!(format_hex_prefix(&[0x00, 0x0a, 0xfe, 0xff]), "000afeff");
        let long = vec![0xab; SEED_GUARD_HEX_BYTES_MAX + 10];
        let encoded = format_hex_prefix(&long);
        assert_eq!(encoded.len(), SEED_GUARD_HEX_BYTES_MAX * 2);
    }
}
