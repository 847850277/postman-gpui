#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| postman_flow_fuzz::sensitive_values(data));
