#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| pneumatic::fuzzing::monitor_config(data));
