#[paralegal::marker(private, return)]
fn lan_hash() -> [u8; 32] {
    [17; 32]
}

#[paralegal::marker(private, return)]
fn lan_path() -> &'static str {
    "/nix/store/synthetic-private"
}

// The only authorized key originates independently of either private source.
// This models the output of the public proof gate, not the proof itself.
#[paralegal::marker(approved, return)]
fn proven_hash() -> [u8; 32] {
    [42; 32]
}

#[paralegal::marker(dht, arguments = [0])]
fn publish(key: ContentKey) -> [u8; 32] {
    key.0
}

#[paralegal::marker(log, arguments = [0])]
fn diagnostic(value: String) -> String {
    value
}

#[paralegal::marker(allowed, arguments = [0])]
fn publish_verified(key: ContentKey) -> [u8; 32] {
    key.0
}

#[paralegal::marker(redacted, arguments = [0])]
fn safe_log(value: String) -> String {
    value
}

#[paralegal::marker(channel, arguments = [0])]
fn queued_log(value: String) -> String {
    value
}

#[paralegal::marker(via_trait, arguments = [0])]
fn trait_log(value: String) -> String {
    value
}

#[paralegal::marker(via_async, arguments = [0])]
fn async_log(value: String) -> String {
    value
}

#[paralegal::analyze]
pub fn forbidden_publication() -> [u8; 32] {
    publish(ContentKey::derive_from_signed_nar_hash(&lan_hash()))
}

#[paralegal::analyze]
pub fn authorized_publication() -> [u8; 32] {
    publish_verified(ContentKey::derive_from_signed_nar_hash(&proven_hash()))
}

#[paralegal::analyze]
pub fn forbidden_log() -> String {
    diagnostic(lan_path().to_owned())
}

#[paralegal::analyze]
pub fn default_log() -> String {
    safe_log(default_render(lan_path()))
}

fn default_render(path: &str) -> String {
    PrivacyPolicy::default().store_path(path)
}

trait Format {
    fn render(&self, path: &str) -> String;
}
impl Format for PrivacyPolicy {
    fn render(&self, path: &str) -> String {
        self.store_path(path)
    }
}
fn render(policy: &impl Format, path: &str) -> String {
    policy.render(path)
}

#[paralegal::analyze]
pub fn trait_boundary() -> String {
    let policy = PrivacyPolicy {
        diagnostics_opt_in: true,
    };
    // A verbose rendering forwarded to a public sink without authorization.
    trait_log(render(&policy, lan_path()))
}

#[paralegal::analyze]
pub fn channel_boundary() -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(lan_path()).unwrap();
    queued_log(rx.recv().unwrap().to_owned())
}

async fn forward(path: &str) -> String {
    path.to_owned()
}

#[paralegal::analyze]
pub async fn async_boundary() -> String {
    async_log(forward(lan_path()).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disclosure_oracle() {
        use std::{
            future::Future,
            task::{Context, Poll, Waker},
        };
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(
            Box::pin(async_boundary()).as_mut().poll(&mut cx),
            Poll::Ready(lan_path().to_owned())
        );
        for value in [forbidden_log(), trait_boundary(), channel_boundary()] {
            assert_eq!(value, lan_path());
        }
        assert_eq!(
            default_log(),
            "<redacted-store-path>",
            "default rendering exposed the synthetic path"
        );
        assert_eq!(
            forbidden_publication(),
            blake3::derive_key(CONTENT_KEY_CONTEXT, &lan_hash())
        );
        assert_eq!(
            authorized_publication(),
            blake3::derive_key(CONTENT_KEY_CONTEXT, &proven_hash())
        );
        assert_ne!(authorized_publication(), forbidden_publication());
    }
}
