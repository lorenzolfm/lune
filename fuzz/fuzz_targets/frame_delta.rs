#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| lune_mux::screen::fuzz::frame_delta(data));
