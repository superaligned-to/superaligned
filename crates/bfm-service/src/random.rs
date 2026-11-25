//! The source of randomness, injectable for tests.

use std::sync::Arc;

use sha2::{Digest, Sha256};

/// Injectable operating-system randomness for generic engine identifiers.
pub trait Randomness: Send + Sync {
    fn bytes(&self, count: usize) -> Vec<u8>;
}

/// Production randomness from the operating system.
pub struct OsRandomness;

impl Randomness for OsRandomness {
    fn bytes(&self, count: usize) -> Vec<u8> {
        let mut buffer = vec![0_u8; count];
        if getrandom::fill(&mut buffer).is_err() {
            panic!("the operating system random source failed");
        }
        buffer
    }
}

impl<T: Randomness + ?Sized> Randomness for Arc<T> {
    fn bytes(&self, count: usize) -> Vec<u8> {
        (**self).bytes(count)
    }
}

pub type RandomFn = Arc<dyn Randomness>;

#[must_use]
pub fn os_randomness() -> RandomFn {
    Arc::new(OsRandomness)
}

#[must_use]
pub fn random_id(random: &dyn Randomness) -> String {
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&random.bytes(16)[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

#[must_use]
pub fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

#[must_use]
pub fn sha256_hex(text: &str) -> String {
    hex_lower(&Sha256::digest(text.as_bytes()))
}
