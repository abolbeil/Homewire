//! Sends one wake-up signal: `cargo run --example wake -- 00-11-22-33-44-55`
fn main() {
    let mac = std::env::args().nth(1).and_then(|a| homewire_proto::wake::parse_mac(&a)).expect("a network card address");
    println!("{} packets sent", homewire_proto::wake::send(&[mac], None, false));
}
