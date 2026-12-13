use std::ffi::c_void;
use std::mem;
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use objc2_audio_toolbox::{
    AURenderCallbackStruct, AudioComponentDescription, AudioComponentFindNext,
    AudioComponentInstanceDispose, AudioComponentInstanceNew, AudioOutputUnitStart,
    AudioOutputUnitStop, AudioUnit, AudioUnitGetProperty, AudioUnitInitialize, AudioUnitRender,
    AudioUnitRenderActionFlags, AudioUnitSetProperty, AudioUnitUninitialize,
    kAUVoiceIOProperty_BypassVoiceProcessing, kAudioOutputUnitProperty_EnableIO,
    kAudioOutputUnitProperty_SetInputCallback, kAudioUnitManufacturer_Apple,
    kAudioUnitProperty_MaximumFramesPerSlice, kAudioUnitProperty_SetRenderCallback,
    kAudioUnitProperty_StreamFormat, kAudioUnitScope_Global, kAudioUnitScope_Input,
    kAudioUnitScope_Output, kAudioUnitSubType_VoiceProcessingIO, kAudioUnitType_Output,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};

use crate::echo::PlaybackMeter;
use crate::mic::{Down, Samples};
use crate::speaker::{Feed, Quiet};

const OUTPUT_BUS: u32 = 0;

const INPUT_BUS: u32 = 1;

const FALLBACK_RATE: f64 = 48_000.0;

const MAX_FRAMES: u32 = 4096;

const MAX_FRAMES_HARD: usize = 65_536;

const _: () = assert!(MAX_FRAMES >= 512);
const _: () = assert!(MAX_FRAMES_HARD >= MAX_FRAMES as usize);

pub(crate) struct PlaybackSlot {
    pub feed: Arc<Feed>,
    pub quiet: Quiet,
}

pub(crate) struct CaptureSlot {
    pub heard: Sender<Samples>,
    pub down: Down,
}

struct Shared {
    output: Mutex<Option<PlaybackSlot>>,
    input: Mutex<Option<CaptureSlot>>,
    meter: Arc<PlaybackMeter>,
}

struct RenderCtx {
    shared: Arc<Shared>,
}

struct InputCtx {
    unit: AudioUnit,
    shared: Arc<Shared>,
    scratch: Vec<f32>,
}

pub(crate) struct Unit {
    raw: AudioUnit,
    started: bool,
    initialized: bool,
    out_rate: u32,
    in_rate: u32,
    shared: Arc<Shared>,
    render_ctx: Option<*mut RenderCtx>,
    input_ctx: Option<*mut InputCtx>,
}

#[expect(
    unsafe_code,
    reason = "CoreAudio AudioUnit is managed under Echo's mutex and stopped before disposal"
)]
unsafe impl Send for Unit {}

impl Unit {
    pub(crate) fn start(meter: Arc<PlaybackMeter>) -> Result<Self, String> {
        let desc = AudioComponentDescription {
            componentType: kAudioUnitType_Output,
            componentSubType: kAudioUnitSubType_VoiceProcessingIO,
            componentManufacturer: kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0,
        };
        #[expect(
            unsafe_code,
            reason = "CoreAudio VoiceProcessingIO instantiation via C API"
        )]
        let raw = unsafe {
            let component = AudioComponentFindNext(ptr::null_mut(), NonNull::from(&desc));
            if component.is_null() {
                return Err("macOS VoiceProcessingIO audio unit is unavailable".to_owned());
            }
            let mut instance: AudioUnit = ptr::null_mut();
            let status = AudioComponentInstanceNew(component, NonNull::from(&mut instance));
            check(status, "open voice processing audio unit")?;
            if instance.is_null() {
                return Err("macOS VoiceProcessingIO audio unit came back null".to_owned());
            }
            instance
        };
        let shared = Arc::new(Shared {
            output: Mutex::new(None),
            input: Mutex::new(None),
            meter,
        });
        let mut unit = Self {
            raw,
            started: false,
            initialized: false,
            out_rate: FALLBACK_RATE as u32,
            in_rate: FALLBACK_RATE as u32,
            shared,
            render_ctx: None,
            input_ctx: None,
        };
        unit.configure()?;
        Ok(unit)
    }

    pub(crate) fn out_rate(&self) -> u32 {
        self.out_rate
    }

    pub(crate) fn set_output(&self, slot: Option<PlaybackSlot>) {
        *self
            .shared
            .output
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = slot;
    }

    pub(crate) fn set_input(&self, heard: Option<Sender<Samples>>) {
        let slot = heard.map(|heard| CaptureSlot {
            heard,
            down: Down::new(1, self.in_rate),
        });
        *self
            .shared
            .input
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = slot;
    }

    fn configure(&mut self) -> Result<(), String> {
        let enable: u32 = 1;
        set_prop(
            self.raw,
            kAudioOutputUnitProperty_EnableIO,
            kAudioUnitScope_Input,
            INPUT_BUS,
            &enable,
            "enable voice processing input",
        )?;
        set_prop(
            self.raw,
            kAudioOutputUnitProperty_EnableIO,
            kAudioUnitScope_Output,
            OUTPUT_BUS,
            &enable,
            "enable voice processing output",
        )?;
        let bypass: u32 = 0;
        set_prop(
            self.raw,
            kAUVoiceIOProperty_BypassVoiceProcessing,
            kAudioUnitScope_Global,
            OUTPUT_BUS,
            &bypass,
            "enable echo cancellation",
        )?;

        let out_hw_rate = hardware_rate(self.raw, kAudioUnitScope_Output, OUTPUT_BUS);
        let in_hw_rate = hardware_rate(self.raw, kAudioUnitScope_Input, INPUT_BUS);
        let out_rate = out_hw_rate.or(in_hw_rate).unwrap_or(FALLBACK_RATE);
        let in_rate = in_hw_rate.or(out_hw_rate).unwrap_or(FALLBACK_RATE);
        self.out_rate = out_rate.round().max(1.0) as u32;
        self.in_rate = in_rate.round().max(1.0) as u32;
        assert!((8_000..=192_000).contains(&self.out_rate));
        assert!((8_000..=192_000).contains(&self.in_rate));

        let out_format = mono_f32(out_rate);
        set_prop(
            self.raw,
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Input,
            OUTPUT_BUS,
            &out_format,
            "set voice processing output format",
        )?;
        let in_format = mono_f32(in_rate);
        set_prop(
            self.raw,
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Output,
            INPUT_BUS,
            &in_format,
            "set voice processing input format",
        )?;
        let max_frames = MAX_FRAMES;
        // Advisory: CoreAudio HAL may own slice size; input_proc enforces MAX_FRAMES_HARD.
        let _ = set_prop(
            self.raw,
            kAudioUnitProperty_MaximumFramesPerSlice,
            kAudioUnitScope_Global,
            OUTPUT_BUS,
            &max_frames,
            "set voice processing max frames",
        );

        let render_ptr = Box::into_raw(Box::new(RenderCtx {
            shared: Arc::clone(&self.shared),
        }));
        self.render_ctx = Some(render_ptr);
        let render_cb = AURenderCallbackStruct {
            inputProc: Some(render_proc),
            inputProcRefCon: render_ptr.cast::<c_void>(),
        };
        set_prop(
            self.raw,
            kAudioUnitProperty_SetRenderCallback,
            kAudioUnitScope_Input,
            OUTPUT_BUS,
            &render_cb,
            "register voice processing render callback",
        )?;

        let input_ptr = Box::into_raw(Box::new(InputCtx {
            unit: self.raw,
            shared: Arc::clone(&self.shared),
            scratch: vec![0.0; MAX_FRAMES as usize],
        }));
        self.input_ctx = Some(input_ptr);
        let input_cb = AURenderCallbackStruct {
            inputProc: Some(input_proc),
            inputProcRefCon: input_ptr.cast::<c_void>(),
        };
        set_prop(
            self.raw,
            kAudioOutputUnitProperty_SetInputCallback,
            kAudioUnitScope_Global,
            INPUT_BUS,
            &input_cb,
            "register voice processing input callback",
        )?;

        #[expect(unsafe_code, reason = "CoreAudio initialize and start calls")]
        unsafe {
            check(AudioUnitInitialize(self.raw), "initialize voice processing")?;
            self.initialized = true;
            check(AudioOutputUnitStart(self.raw), "start voice processing")?;
            self.started = true;
        }
        Ok(())
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        #[expect(
            unsafe_code,
            reason = "stop and dispose CoreAudio unit before freeing callback contexts"
        )]
        unsafe {
            if self.started {
                let _ = AudioOutputUnitStop(self.raw);
            }
            if self.initialized {
                let _ = AudioUnitUninitialize(self.raw);
            }
            let _ = AudioComponentInstanceDispose(self.raw);
            if let Some(ptr) = self.render_ctx.take() {
                drop(Box::from_raw(ptr));
            }
            if let Some(ptr) = self.input_ctx.take() {
                drop(Box::from_raw(ptr));
            }
        }
    }
}

fn check(status: i32, action: &str) -> Result<(), String> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!("could not {action}: CoreAudio status {status}"))
    }
}

fn set_prop<T>(
    unit: AudioUnit,
    id: u32,
    scope: u32,
    element: u32,
    value: &T,
    action: &str,
) -> Result<(), String> {
    const {
        assert!(mem::size_of::<T>() > 0);
        assert!(mem::size_of::<T>() <= u32::MAX as usize);
    }
    let size = mem::size_of::<T>() as u32;
    #[expect(unsafe_code, reason = "CoreAudio AudioUnitSetProperty FFI call")]
    let status = unsafe {
        AudioUnitSetProperty(
            unit,
            id,
            scope,
            element,
            ptr::from_ref(value).cast::<c_void>(),
            size,
        )
    };
    check(status, action)
}

fn hardware_rate(unit: AudioUnit, scope: u32, element: u32) -> Option<f64> {
    let mut format = AudioStreamBasicDescription {
        mSampleRate: 0.0,
        mFormatID: 0,
        mFormatFlags: 0,
        mBytesPerPacket: 0,
        mFramesPerPacket: 0,
        mBytesPerFrame: 0,
        mChannelsPerFrame: 0,
        mBitsPerChannel: 0,
        mReserved: 0,
    };
    const {
        assert!(mem::size_of::<AudioStreamBasicDescription>() <= u32::MAX as usize);
    }
    let mut size = mem::size_of::<AudioStreamBasicDescription>() as u32;
    #[expect(unsafe_code, reason = "CoreAudio AudioUnitGetProperty FFI call")]
    let status = unsafe {
        AudioUnitGetProperty(
            unit,
            kAudioUnitProperty_StreamFormat,
            scope,
            element,
            NonNull::from(&mut format).cast::<c_void>(),
            NonNull::from(&mut size),
        )
    };
    if status == 0 && format.mSampleRate >= 8_000.0 && format.mSampleRate <= 192_000.0 {
        Some(format.mSampleRate)
    } else {
        None
    }
}

fn mono_f32(rate: f64) -> AudioStreamBasicDescription {
    assert!(rate.is_finite() && rate > 0.0);
    let bytes = mem::size_of::<f32>() as u32;
    AudioStreamBasicDescription {
        mSampleRate: rate,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: bytes,
        mFramesPerPacket: 1,
        mBytesPerFrame: bytes,
        mChannelsPerFrame: 1,
        mBitsPerChannel: bytes * 8,
        mReserved: 0,
    }
}

#[expect(
    unsafe_code,
    reason = "CoreAudio render callback invoked on the real-time audio thread"
)]
unsafe extern "C-unwind" fn render_proc(
    in_ref_con: NonNull<c_void>,
    _io_action_flags: NonNull<AudioUnitRenderActionFlags>,
    _in_time_stamp: NonNull<AudioTimeStamp>,
    _in_bus_number: u32,
    in_number_frames: u32,
    io_data: *mut AudioBufferList,
) -> i32 {
    let frames = in_number_frames as usize;
    if io_data.is_null() || frames == 0 {
        return 0;
    }
    let ctx = unsafe { in_ref_con.cast::<RenderCtx>().as_ref() };
    let buffer = unsafe {
        if (*io_data).mNumberBuffers == 0 {
            return 0;
        }
        (*io_data).mBuffers[0]
    };
    let Some(byte_len) = frames.checked_mul(mem::size_of::<f32>()) else {
        return 0;
    };
    let data = buffer.mData.cast::<f32>();
    if data.is_null() || !data.is_aligned() || (buffer.mDataByteSize as usize) < byte_len {
        return 0;
    }
    let out = unsafe { slice::from_raw_parts_mut(data, frames) };
    let mut sum_sq = 0.0f32;
    let output_guard = ctx
        .shared
        .output
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(slot) = output_guard.as_ref() {
        let silent =
            slot.quiet.cut.load(Ordering::Relaxed) || slot.quiet.held.load(Ordering::Relaxed);
        let mut waiting = slot
            .feed
            .samples
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut taken = 0u64;
        for sample in out.iter_mut() {
            let next = if silent { None } else { waiting.pop_front() };
            taken += u64::from(next.is_some());
            let value = next.unwrap_or(0.0);
            *sample = value;
            sum_sq += value * value;
        }
        slot.feed.taken.fetch_add(taken, Ordering::Relaxed);
    } else {
        out.fill(0.0);
    }
    drop(output_guard);
    let rms = (sum_sq / frames as f32).sqrt();
    ctx.shared.meter.record_rms(rms);
    0
}

#[expect(
    unsafe_code,
    reason = "CoreAudio input callback invoked on the real-time audio thread"
)]
unsafe extern "C-unwind" fn input_proc(
    in_ref_con: NonNull<c_void>,
    io_action_flags: NonNull<AudioUnitRenderActionFlags>,
    in_time_stamp: NonNull<AudioTimeStamp>,
    in_bus_number: u32,
    in_number_frames: u32,
    _io_data: *mut AudioBufferList,
) -> i32 {
    let frames = in_number_frames as usize;
    if frames == 0 || frames > MAX_FRAMES_HARD {
        return 0;
    }
    let ctx = unsafe { in_ref_con.cast::<InputCtx>().as_mut() };
    if ctx.scratch.len() < frames {
        ctx.scratch.resize(frames, 0.0);
    }
    let Some(byte_len) = frames.checked_mul(mem::size_of::<f32>()) else {
        return 0;
    };
    let Ok(data_byte_size) = u32::try_from(byte_len) else {
        return 0;
    };
    let mut buffer_list = AudioBufferList {
        mNumberBuffers: 1,
        mBuffers: [AudioBuffer {
            mNumberChannels: 1,
            mDataByteSize: data_byte_size,
            mData: ctx.scratch.as_mut_ptr().cast::<c_void>(),
        }],
    };
    let status = unsafe {
        AudioUnitRender(
            ctx.unit,
            io_action_flags.as_ptr(),
            in_time_stamp,
            in_bus_number,
            in_number_frames,
            NonNull::from(&mut buffer_list),
        )
    };
    if status != 0 {
        return status;
    }
    let rendered =
        (buffer_list.mBuffers[0].mDataByteSize as usize / mem::size_of::<f32>()).min(frames);
    if rendered == 0 {
        return 0;
    }
    let mut input_guard = ctx
        .shared
        .input
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(slot) = input_guard.as_mut() {
        let mut batch = Vec::with_capacity(rendered);
        slot.down
            .push(ctx.scratch[..rendered].iter().copied(), &mut batch);
        if !batch.is_empty() {
            let _ = slot.heard.send(Ok(batch));
        }
    }
    0
}
