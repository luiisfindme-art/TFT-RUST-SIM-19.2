//! Random numbers for the simulator.
//!
//! Every random number starts as a `rand()` value of 31 bits, turned into a float as Unreal's `FMath::FRand` does:
//! `(rand() & 0xffffff) / 16777215` as an `f32`. The simulator therefore takes any source of `rand()` values
//! ([`Rand`]). [`PyRandom`] is a seeded one: MT19937 with the seeding and the draws of CPython's `random.Random`.

pub mod tape;

/// A source of the game's `rand()` values (0 ..= 2^31 - 1).
pub trait Rand {
    fn rand(&mut self) -> u32;

    /// `FMath::FRand`: `(rand() & 0xffffff) / 16777215`, as an `f32`.
    #[inline]
    fn frand(&mut self) -> f32 {
        (self.rand() & 0xff_ffff) as f32 / 16_777_215.0f32
    }
}

impl<F: FnMut() -> u32> Rand for F {
    #[inline]
    fn rand(&mut self) -> u32 {
        self()
    }
}

/// A source that always gives the same answer.
pub struct Fixed(pub u32);

impl Rand for Fixed {
    #[inline]
    fn rand(&mut self) -> u32 {
        self.0
    }
}

const N: usize = 624;
const M: usize = 397;

/// CPython's `random.Random`: MT19937 seeded like `random.seed(int)`.
#[derive(Clone)]
pub struct PyRandom {
    mt: [u32; N],
    index: usize,
}

impl PyRandom {
    /// `random.Random(seed)` for a non-negative integer seed that fits in 128 bits.
    pub fn new(seed: u128) -> Self {
        // CPython splits abs(seed) into 32-bit words, least significant first (at least one word).
        let mut key = Vec::new();
        let mut s = seed;
        loop {
            key.push(s as u32);
            s >>= 32;
            if s == 0 {
                break;
            }
        }
        let mut r = PyRandom { mt: [0; N], index: N };
        r.init_by_array(&key);
        r
    }

    fn init_genrand(&mut self, s: u32) {
        self.mt[0] = s;
        for i in 1..N {
            let prev = self.mt[i - 1];
            self.mt[i] = 1_812_433_253u32.wrapping_mul(prev ^ (prev >> 30)).wrapping_add(i as u32);
        }
        self.index = N;
    }

    fn init_by_array(&mut self, key: &[u32]) {
        self.init_genrand(19_650_218);
        let (mut i, mut j) = (1usize, 0usize);
        let mut k = N.max(key.len());
        while k > 0 {
            let prev = self.mt[i - 1];
            self.mt[i] = (self.mt[i] ^ (prev ^ (prev >> 30)).wrapping_mul(1_664_525))
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= N {
                self.mt[0] = self.mt[N - 1];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
            k -= 1;
        }
        k = N - 1;
        while k > 0 {
            let prev = self.mt[i - 1];
            self.mt[i] = (self.mt[i] ^ (prev ^ (prev >> 30)).wrapping_mul(1_566_083_941)).wrapping_sub(i as u32);
            i += 1;
            if i >= N {
                self.mt[0] = self.mt[N - 1];
                i = 1;
            }
            k -= 1;
        }
        self.mt[0] = 0x8000_0000;
        self.index = N;
    }

    fn twist(&mut self) {
        for i in 0..N {
            let y = (self.mt[i] & 0x8000_0000) | (self.mt[(i + 1) % N] & 0x7fff_ffff);
            let mut v = self.mt[(i + M) % N] ^ (y >> 1);
            if y & 1 != 0 {
                v ^= 0x9908_b0df;
            }
            self.mt[i] = v;
        }
        self.index = 0;
    }

    /// One 32-bit output of MT19937.
    #[inline]
    pub fn genrand_u32(&mut self) -> u32 {
        if self.index >= N {
            self.twist();
        }
        let mut y = self.mt[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }

    /// `getrandbits(k)` for 1 <= k <= 32.
    #[inline]
    pub fn getrandbits(&mut self, k: u32) -> u32 {
        debug_assert!((1..=32).contains(&k));
        self.genrand_u32() >> (32 - k)
    }

    /// `random()`: a double in [0, 1) from two outputs.
    pub fn random(&mut self) -> f64 {
        let a = (self.genrand_u32() >> 5) as f64;
        let b = (self.genrand_u32() >> 6) as f64;
        (a * 67_108_864.0 + b) * (1.0 / 9_007_199_254_740_992.0)
    }

    /// `random.Random(text)`: the seeding from a string (`random.seed(a, version=2)`): the seed is the big-endian
    /// integer of the text's UTF-8 bytes followed by their SHA-512 digest, cut into 32-bit words least significant
    /// first, as for any integer seed.
    pub fn from_text(text: &str) -> Self {
        let mut bytes = text.as_bytes().to_vec();
        bytes.extend_from_slice(&sha512(text.as_bytes()));
        // the integer's own bytes: leading zero bytes are no part of it
        let first = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
        let le: Vec<u8> = bytes[first..].iter().rev().copied().collect();
        let mut key: Vec<u32> = le
            .chunks(4)
            .map(|c| {
                let mut w = [0u8; 4];
                w[..c.len()].copy_from_slice(c);
                u32::from_le_bytes(w)
            })
            .collect();
        if key.is_empty() {
            key.push(0);
        }
        let mut r = PyRandom { mt: [0; N], index: N };
        r.init_by_array(&key);
        r
    }

    /// `getrandbits(k)` for 1 <= k <= 64: 32-bit words least significant first, the last one cut to what is left.
    pub fn getrandbits_wide(&mut self, k: u32) -> u64 {
        assert!((1..=64).contains(&k));
        if k <= 32 {
            return self.getrandbits(k) as u64;
        }
        let low = self.genrand_u32() as u64;
        let high = (self.genrand_u32() >> (64 - k)) as u64;
        low | (high << 32)
    }

    /// `randrange(n)` for 0 < n <= 2^63: draws of n's bit length until one is below n.
    pub fn randbelow(&mut self, n: u64) -> u64 {
        assert!(n > 0 && n <= 1 << 63);
        let k = 64 - n.leading_zeros();
        loop {
            let r = self.getrandbits_wide(k);
            if r < n {
                return r;
            }
        }
    }
}

/// SHA-512 (FIPS 180-4), for the seeding from a string ([`PyRandom::from_text`]).
pub fn sha512(data: &[u8]) -> [u8; 64] {
    const K: [u64; 80] = [
        0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc, 0x3956c25bf348b538,
        0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118, 0xd807aa98a3030242, 0x12835b0145706fbe,
        0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2, 0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235,
        0xc19bf174cf692694, 0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
        0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5, 0x983e5152ee66dfab,
        0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4, 0xc6e00bf33da88fc2, 0xd5a79147930aa725,
        0x06ca6351e003826f, 0x142929670a0e6e70, 0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed,
        0x53380d139d95b3df, 0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
        0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30, 0xd192e819d6ef5218,
        0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8, 0x19a4c116b8d2d0c8, 0x1e376c085141ab53,
        0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8, 0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373,
        0x682e6ff3d6b2b8a3, 0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
        0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b, 0xca273eceea26619c,
        0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178, 0x06f067aa72176fba, 0x0a637dc5a2c898a6,
        0x113f9804bef90dae, 0x1b710b35131c471b, 0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc,
        0x431d67c49c100d4c, 0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
    ];
    let mut h: [u64; 8] = [
        0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1, 0x510e527fade682d1,
        0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
    ];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 128 != 112 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u128) * 8).to_be_bytes());
    for block in msg.chunks(128) {
        let mut w = [0u64; 80];
        for i in 0..16 {
            w[i] = u64::from_be_bytes(block[i * 8..i * 8 + 8].try_into().unwrap());
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 64];
    for (i, x) in h.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&x.to_be_bytes());
    }
    out
}

impl Rand for PyRandom {
    /// `random.Random(seed).getrandbits(31)`.
    #[inline]
    fn rand(&mut self) -> u32 {
        self.getrandbits(31)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // the first values of `random.Random(3)` and of a seed wider than 64 bits
    #[test]
    fn matches_python_getrandbits() {
        let mut r = PyRandom::new(3);
        let v: Vec<u32> = (0..5).map(|_| r.rand()).collect();
        assert_eq!(v, [511025150, 1272686665, 1168723365, 280080820, 794472658]);
        let mut r = PyRandom::new(123456789012345678901234567890);
        let v: Vec<u32> = (0..3).map(|_| r.rand()).collect();
        assert_eq!(v, [1562312523, 473536810, 342567631]);
    }

    #[test]
    fn matches_python_random() {
        let mut r = PyRandom::new(0);
        let v: Vec<u32> = (0..3).map(|_| r.rand()).collect();
        assert_eq!(v, [1813382118, 827307999, 1627694678]);
        assert_eq!(r.random(), 0.890243920837131);
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    // FIPS 180-4's examples (one block, an empty message, two blocks)
    #[test]
    fn sha512_is_the_standards() {
        assert_eq!(hex(&sha512(b"abc")), "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f");
        assert_eq!(hex(&sha512(b"")), "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e");
        assert_eq!(hex(&sha512(b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu")), "8e959b75dae313da8cf4f72814fc143f8f7779c6eb9f7fa17299aeadb6889018501d289e4900f7e4331b99dec4b5433ac7d329eeb6dd26545e96e55b874be909");
    }

    // randbelow takes words of the bound's bit length and throws away those at or above it: with a bound of 2^62
    // a draw is two outputs, the second's top 31 bits over the first's 32, kept when bit 62 is clear
    #[test]
    fn randbelow_is_getrandbits_with_rejection() {
        let mut a = PyRandom::new(5);
        let mut b = PyRandom::new(5);
        for _ in 0..50 {
            let got = a.randbelow(1 << 62);
            let want = loop {
                let lo = b.genrand_u32() as u64;
                let hi = (b.genrand_u32() >> 1) as u64;
                let r = lo | (hi << 32);
                if r < 1 << 62 {
                    break r;
                }
            };
            assert_eq!(got, want);
        }
        let mut c = PyRandom::new(5);
        let mut d = PyRandom::new(5);
        assert_eq!(c.randbelow(1000) as u32, loop {
            let r = d.getrandbits(10);
            if r < 1000 {
                break r;
            }
        });
    }

    #[test]
    fn frand_is_the_games() {
        assert_eq!(Fixed(0xff_ffff).frand(), 1.0);
        assert_eq!(Fixed(0).frand(), 0.0);
    }
}

/// One generator shared by several users (the match, the army worlds, the fights): every draw borrows it for that
/// draw only.
#[derive(Clone)]
pub struct SharedRand(pub std::rc::Rc<std::cell::RefCell<Box<dyn Rand>>>);

impl SharedRand {
    pub fn new(r: Box<dyn Rand>) -> SharedRand {
        SharedRand(std::rc::Rc::new(std::cell::RefCell::new(r)))
    }
}

impl Rand for SharedRand {
    fn rand(&mut self) -> u32 {
        self.0.borrow_mut().rand()
    }
}
