#![no_main]
use libfuzzer_sys::fuzz_target;

// Zero exhausts retries. 1..=3 close a relay while a direct dial is pending.
// The production DCUtR behaviour is reused across sessions.
fuzz_target!(|input: &[u8]| {
    let events: Vec<_> = input.iter().take(32).map(|byte| byte % 4).collect();
    libp2p_dcutr::check_relay_cleanup(&events);
});
