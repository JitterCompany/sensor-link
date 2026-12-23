//! Test data that a network cannot compress and a server can check.

pub const BLOCK_LEN: usize = 4096;

/// Uploads repeat this block.
pub static BLOCK: [u8; BLOCK_LEN] = random_block();

/// Xorshift32
const fn random_block() -> [u8; BLOCK_LEN] {
    let mut block = [0; BLOCK_LEN];
    let mut state: u32 = 0x9E37_79B9;
    let mut i = 0;
    while i < BLOCK_LEN {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        block[i] = (state >> 24) as u8;
        i += 1;
    }
    block
}

/// The pattern from its start, as long as needed
pub fn bytes() -> impl Iterator<Item = u8> {
    BLOCK.iter().copied().cycle()
}
