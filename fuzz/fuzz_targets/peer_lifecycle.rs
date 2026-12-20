#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    fabric_libp2p::fuzz_support::peer_lifecycle(input);
});
