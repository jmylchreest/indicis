//! Public parsers only. No filesystem or network access.
#![no_main]
use indicis::{Request, Segment, v1};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|bytes: &[u8]| {
    if bytes.len() <= 65536 {
        let _ = v1::run(bytes);
        let _ = Segment::read_from(bytes);
        if let Ok(q) = std::str::from_utf8(bytes) {
            let _ = Request::parse(q);
        }
    }
});
