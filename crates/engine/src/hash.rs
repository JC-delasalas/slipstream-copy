use md5::Md5;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HashAlgo {
    Xxh3,
    Blake3,
    Sha256,
    Sha1,
    Md5,
    Crc32,
}

impl HashAlgo {
    pub const ALL: [HashAlgo; 6] =
        [Self::Xxh3, Self::Blake3, Self::Sha256, Self::Sha1, Self::Md5, Self::Crc32];
    pub fn name(self) -> &'static str {
        match self {
            Self::Xxh3 => "xxh3",
            Self::Blake3 => "blake3",
            Self::Sha256 => "sha256",
            Self::Sha1 => "sha1",
            Self::Md5 => "md5",
            Self::Crc32 => "crc32",
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.name().eq_ignore_ascii_case(s))
    }
}

pub enum Hasher {
    Xxh3(Box<xxhash_rust::xxh3::Xxh3>),
    Blake3(Box<blake3::Hasher>),
    Sha256(Sha256),
    Sha1(Sha1),
    Md5(Md5),
    Crc32(crc32fast::Hasher),
}

impl Hasher {
    pub fn new(algo: HashAlgo) -> Self {
        match algo {
            HashAlgo::Xxh3 => Self::Xxh3(Box::default()),
            HashAlgo::Blake3 => Self::Blake3(Box::default()),
            HashAlgo::Sha256 => Self::Sha256(Sha256::new()),
            HashAlgo::Sha1 => Self::Sha1(Sha1::new()),
            HashAlgo::Md5 => Self::Md5(Md5::new()),
            HashAlgo::Crc32 => Self::Crc32(crc32fast::Hasher::new()),
        }
    }
    pub fn update(&mut self, data: &[u8]) {
        match self {
            Self::Xxh3(h) => h.update(data),
            Self::Blake3(h) => {
                h.update(data);
            }
            Self::Sha256(h) => h.update(data),
            Self::Sha1(h) => h.update(data),
            Self::Md5(h) => h.update(data),
            Self::Crc32(h) => h.update(data),
        }
    }
    /// Lowercase hex digest. XXH3 is the 128-bit variant.
    pub fn finish(self) -> String {
        match self {
            Self::Xxh3(h) => format!("{:032x}", h.digest128()),
            Self::Blake3(h) => h.finalize().to_hex().to_string(),
            Self::Sha256(h) => hex(&h.finalize()),
            Self::Sha1(h) => hex(&h.finalize()),
            Self::Md5(h) => hex(&h.finalize()),
            Self::Crc32(h) => format!("{:08x}", h.finalize()),
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Hash a whole file through the OS cache.
pub fn hash_file(path: &Path, algo: HashAlgo) -> std::io::Result<String> {
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut h = Hasher::new(algo);
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(h.finish());
        }
        h.update(&buf[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn known_vectors() {
        let d = |a| {
            let mut h = Hasher::new(a);
            h.update(b"a");
            h.update(b"bc");
            h.finish()
        };
        assert_eq!(d(HashAlgo::Md5), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(d(HashAlgo::Sha1), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            d(HashAlgo::Sha256),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(d(HashAlgo::Crc32), "352441c2");
        assert_eq!(
            d(HashAlgo::Blake3),
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
        assert_eq!(d(HashAlgo::Xxh3), "06b05ab6733a618578af5f94892f3950");
    }
}
