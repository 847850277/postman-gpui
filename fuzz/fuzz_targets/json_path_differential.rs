#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| postman_flow_fuzz::json_path_differential(data));
