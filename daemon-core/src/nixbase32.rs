//! Nix's base-32 encoding - the canonical string form of a `NarHash` (task-48).
//!
//! Nix writes content hashes as `<algo>:<base32>` using its OWN base-32 alphabet
//! (`0123456789abcdfghijklmnpqrsvwxyz` - 32 chars, deliberately omitting `e o u t`
//! to avoid rendering rude words and ambiguous glyphs). This is NOT RFC 4648
//! base32, and NOT hex, so we cannot reuse a plain-hex codec (the lowercase-hex
//! codec for the fixed-width byte identities now lives in the `peer-fabric` seam
//! crate): a `NarHash` is the value Nix SIGNS and a narinfo carries verbatim, so
//! the claim wire key must be
//! byte-identical to what Nix produced. A sha256 is 32 bytes -> exactly 52 base-32
//! chars.
//!
//! The alphabet is entirely lowercase, so decode is lowercase-canonical for free:
//! an uppercase or otherwise off-alphabet character is simply not found and is
//! rejected. Decode also rejects a NON-CANONICAL final char (one whose high bits
//! spill past the 256th bit), so exactly one string encodes each digest - the
//! property a frozen interop key needs.
//!
//! `pub(crate)`: an encoding utility behind the frozen [`crate::claim::NarHashKey`],
//! not itself part of the public API.

/// Nix's base-32 alphabet (lowercase; omits `e o u t`).
pub(crate) const ALPHABET: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";

/// Length of a Nix store-path hash in base-32 characters.
pub(crate) const STORE_HASH_LEN: usize = 32;

/// Whether `b` belongs to Nix's lowercase base-32 alphabet (`0-9`, `a-z` minus `e`, `o`, `t`, `u`).
pub(crate) const fn is_nixbase32_byte(b: u8) -> bool {
    matches!(
        b,
        b'0'..=b'9' | b'a'..=b'd' | b'f'..=b'n' | b'p'..=b's' | b'v'..=b'z'
    )
}

/// Whether `bytes` is a strict 32-byte Nix store-path hash: exact length and every byte
/// in the lowercase Nix base-32 alphabet (no path separators, dots, NUL, whitespace,
/// uppercase, non-ASCII, or omitted letters `e`, `o`, `t`, `u`).
pub(crate) fn is_valid_store_hash_bytes(bytes: &[u8]) -> bool {
    bytes.len() == STORE_HASH_LEN && bytes.iter().all(|&b| is_nixbase32_byte(b))
}

/// The base-32 string length for `byte_len` raw bytes (52 for a 32-byte sha256).
pub(crate) const fn encoded_len(byte_len: usize) -> usize {
    if byte_len == 0 {
        0
    } else {
        (byte_len * 8 - 1) / 5 + 1
    }
}

/// Encode raw bytes in Nix base-32 (the digits emitted high-to-low, matching
/// Nix's `printHash32`).
pub(crate) fn encode(bytes: &[u8]) -> String {
    let len = encoded_len(bytes.len());
    let mut out = String::with_capacity(len);
    for n in (0..len).rev() {
        let bit = n * 5;
        let i = bit / 8;
        let j = bit % 8;
        let here = (bytes[i] as u16) >> j;
        let next = if i + 1 < bytes.len() {
            (bytes[i + 1] as u16) << (8 - j)
        } else {
            0
        };
        out.push(ALPHABET[((here | next) & 0x1f) as usize] as char);
    }
    out
}

/// Why a string was not a canonical Nix base-32 encoding of `N` bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Base32Error {
    /// Not exactly `encoded_len(N)` characters.
    WrongLength { expected: usize, found: usize },
    /// A character outside Nix's base-32 alphabet at `index` (also catches
    /// uppercase, since the alphabet is lowercase).
    BadChar { index: usize },
    /// The final digit carried bits past the digest's last byte - a value that
    /// is well-formed base-32 but does NOT round-trip, so it is not canonical.
    NonCanonicalTail,
}

impl std::fmt::Display for Base32Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Base32Error::WrongLength { expected, found } => {
                write!(f, "expected {expected} base-32 characters, found {found}")
            }
            Base32Error::BadChar { index } => {
                write!(f, "non-base-32 character at index {index}")
            }
            Base32Error::NonCanonicalTail => {
                write!(
                    f,
                    "final base-32 digit is not canonical (spills past the digest)"
                )
            }
        }
    }
}

/// Decode a Nix base-32 string into exactly `N` bytes. Rejects wrong length,
/// off-alphabet characters, and a non-canonical tail.
pub(crate) fn decode_fixed<const N: usize>(s: &str) -> Result<[u8; N], Base32Error> {
    let expected = encoded_len(N);
    if s.len() != expected {
        return Err(Base32Error::WrongLength {
            expected,
            found: s.len(),
        });
    }
    let sb = s.as_bytes();
    let mut out = [0u8; N];
    for n in 0..s.len() {
        // Nix consumes the string in reverse: char at the end is the low digit.
        let c = sb[s.len() - n - 1];
        let digit = ALPHABET
            .iter()
            .position(|&a| a == c)
            .ok_or(Base32Error::BadChar {
                index: s.len() - n - 1,
            })? as u16;
        let bit = n * 5;
        let i = bit / 8;
        let j = bit % 8;
        out[i] |= (digit << j) as u8;
        let carry = digit >> (8 - j);
        if i + 1 < N {
            out[i + 1] |= carry as u8;
        } else if carry != 0 {
            return Err(Base32Error::NonCanonicalTail);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A known Nix sha256 NarHash and its raw bytes (the task-48 `lib` fixture).
    // Pins the codec against Nix's own output, not against our own arithmetic.
    const KNOWN_B32: &str = "06rgb4vfjsg365xwwdjz12qhjnvg3w0agfvyqfp977hp3yk2bczb";
    const KNOWN_BYTES: [u8; 32] = [
        0xeb, 0xb3, 0x25, 0xa6, 0x1f, 0x17, 0x9e, 0x93, 0xae, 0xc3, 0x7e, 0xbb, 0xa7, 0x00, 0x1f,
        0x6f, 0x5b, 0x09, 0xb1, 0x08, 0x5f, 0x36, 0xce, 0x7b, 0x31, 0xe3, 0x69, 0xe9, 0x36, 0x59,
        0x2f, 0x1b,
    ];

    #[test]
    fn matches_nix_known_vector() {
        assert_eq!(encoded_len(32), 52);
        assert_eq!(encode(&KNOWN_BYTES), KNOWN_B32);
        assert_eq!(decode_fixed::<32>(KNOWN_B32).unwrap(), KNOWN_BYTES);
    }

    #[test]
    fn rejects_wrong_length() {
        assert!(matches!(
            decode_fixed::<32>("abc"),
            Err(Base32Error::WrongLength { .. })
        ));
    }

    // ---- properties (TASK-112 policy: fixed seed in `just test`, free in `just prop`) ----

    use proptest::prelude::*;

    /// Encode -> decode is the identity for every width the claim/narinfo surface
    /// uses (sha1 20, sha256 32, sha512 64), and the encoding is exactly
    /// `encoded_len` characters of Nix's own alphabet.
    #[test]
    fn prop_round_trips_every_digest_width() {
        fn check<const N: usize>(bytes: &[u8; N]) -> Result<(), TestCaseError> {
            let s = encode(bytes);
            prop_assert_eq!(s.len(), encoded_len(N));
            prop_assert!(s.bytes().all(|c| ALPHABET.contains(&c)));
            prop_assert_eq!(&decode_fixed::<N>(&s).unwrap(), bytes);
            Ok(())
        }
        crate::prop_support::runner()
            .run(
                &(
                    any::<[u8; 20]>(),
                    any::<[u8; 32]>(),
                    prop::collection::vec(any::<u8>(), 64),
                ),
                |(a, b, c)| {
                    check(&a)?;
                    check(&b)?;
                    check::<64>(&c.try_into().unwrap())
                },
            )
            .unwrap();
    }

    /// Strings of the right length over Nix's alphabet plus near-misses
    /// (the omitted `e o u t`, uppercase).
    fn b32ish(len: usize) -> impl Strategy<Value = String> {
        prop::collection::vec(
            prop::sample::select(b"0123456789abcdfghijklmnpqrsvwxyzeoutAZ".to_vec()),
            len,
        )
        .prop_map(|chars| chars.into_iter().map(char::from).collect())
    }

    /// CANONICALITY (the frozen interop-key rule): whatever decode ACCEPTS is
    /// exactly the encoding of its value, so one digest has one string. A decoder
    /// that silently dropped the high bits of a non-canonical tail, or folded
    /// case, fails here. Rejections are classified correctly.
    #[test]
    fn prop_decode_accepts_only_canonical_strings() {
        crate::prop_support::runner()
            .run(&b32ish(encoded_len(32)), |s| {
                match decode_fixed::<32>(&s) {
                    Ok(bytes) => prop_assert_eq!(encode(&bytes), s),
                    Err(Base32Error::BadChar { index }) => {
                        prop_assert!(!ALPHABET.contains(&s.as_bytes()[index]));
                    }
                    Err(Base32Error::NonCanonicalTail) => {
                        prop_assert!(s.bytes().all(|c| ALPHABET.contains(&c)));
                        // The tail is the FIRST char (the high digit, emitted first).
                        let high = ALPHABET.iter().position(|&a| a == s.as_bytes()[0]).unwrap();
                        prop_assert!(high >= 2, "52*5-256 = 4 spare bits: digits 0,1 fit");
                    }
                    Err(other) => prop_assert!(false, "unexpected {other:?}"),
                }
                Ok(())
            })
            .unwrap();
    }

    /// Any length other than `encoded_len(N)` is a clean `WrongLength`.
    #[test]
    fn prop_wrong_length_is_rejected_first() {
        crate::prop_support::runner()
            .run(&(0usize..120).prop_filter("not 52", |n| *n != 52), |n| {
                let s = "0".repeat(n);
                prop_assert_eq!(
                    decode_fixed::<32>(&s),
                    Err(Base32Error::WrongLength {
                        expected: 52,
                        found: n
                    })
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn rejects_uppercase_and_off_alphabet() {
        // 'E' is uppercase; 'e' is not even in Nix's alphabet - both must fail.
        let mut chars: Vec<u8> = KNOWN_B32.bytes().collect();
        chars[10] = b'E';
        let s: String = chars.iter().map(|&b| b as char).collect();
        assert!(matches!(
            decode_fixed::<32>(&s),
            Err(Base32Error::BadChar { .. })
        ));
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(34)]
    fn proof_is_nixbase32_byte_matches_alphabet_and_rejects_hostile_bytes() {
        let b: u8 = kani::any();
        let valid = is_nixbase32_byte(b);
        assert_eq!(valid, ALPHABET.contains(&b));

        if b == b'/'
            || b == b'\\'
            || b == b'.'
            || b == 0
            || b.is_ascii_whitespace()
            || b.is_ascii_uppercase()
            || b.is_ascii_control()
            || !b.is_ascii()
            || matches!(b, b'e' | b'o' | b't' | b'u')
        {
            assert!(!valid);
        }
        if valid {
            assert!(b.is_ascii_digit() || b.is_ascii_lowercase());
        }
    }

    #[kani::proof]
    #[kani::unwind(36)]
    fn proof_store_hash_bytes_rejects_traversal_and_non_nixbase32() {
        let buf: [u8; 34] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= buf.len());
        let slice = &buf[..len];

        let accepted = is_valid_store_hash_bytes(slice);
        if len != STORE_HASH_LEN {
            assert!(!accepted);
            return;
        }
        if accepted {
            let idx: usize = kani::any();
            kani::assume(idx < STORE_HASH_LEN);
            let b = slice[idx];
            assert_ne!(b, b'/');
            assert_ne!(b, b'\\');
            assert_ne!(b, b'.');
            assert_ne!(b, 0);
            assert!(!b.is_ascii_whitespace());
            assert!(!b.is_ascii_uppercase());
            assert!(!b.is_ascii_control());
            assert!(b.is_ascii());
            assert!(!matches!(b, b'e' | b'o' | b't' | b'u'));
            if idx + 1 < STORE_HASH_LEN {
                assert!(!(slice[idx] == b'.' && slice[idx + 1] == b'.'));
            }
        }
    }
}
