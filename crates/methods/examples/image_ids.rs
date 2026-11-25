//! Prints the guest image id. With RISC0_USE_DOCKER=1 the guest is built reproducibly.
fn main() {
    let id: Vec<u8> = methods::VESTING_ID
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    println!(
        "vesting {}",
        id.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
}
