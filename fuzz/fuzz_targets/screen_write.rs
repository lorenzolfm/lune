#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| lune_mux::screen::fuzz::screen_write(data));
