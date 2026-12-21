// Extra precision check for CodeQL. The private message is consumed on its
// own channel. Only the unrelated channel's public message reaches the sink.
fn independent_log(value: String) -> String {
    value
}

pub fn independent_channels() -> String {
    let (secret_tx, secret_rx) = std::sync::mpsc::channel();
    let (public_tx, public_rx) = std::sync::mpsc::channel();
    secret_tx.send(lan_path()).unwrap();
    public_tx.send("public").unwrap();
    let _ = secret_rx.recv().unwrap();
    independent_log(public_rx.recv().unwrap().to_owned())
}

#[test]
fn separate_receivers() {
    assert_eq!(independent_channels(), "public");
}
