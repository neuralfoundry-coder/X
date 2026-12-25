//! ZIP 암호: WinZip AES(풀기·만들기)와 구형 ZipCrypto(풀기만, FR-ARC-046).

use std::io::{self, Read};

use aes::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, Mac};
use sha1::Sha1;

use crate::entry::{Error, Result, carry};

type Ctr<C> = ctr::Ctr128LE<C>;

pub const TAG_LEN: u64 = 10;
const VERIFY_LEN: usize = 2;
const ROUNDS: u32 = 1000;

enum Cipher {
    A128(Ctr<aes::Aes128>),
    A192(Ctr<aes::Aes192>),
    A256(Ctr<aes::Aes256>),
}

/// 항목 하나의 AES 상태. 카운터는 1에서 시작하는 리틀 엔디언이다.
pub struct Aes {
    cipher: Cipher,
    mac: Hmac<Sha1>,
    pub verify: [u8; VERIFY_LEN],
}

/// 세기(1–3)에 따른 솔트 길이.
pub fn salt_len(strength: u8) -> Option<usize> {
    matches!(strength, 1..=3).then_some(4 + strength as usize * 4)
}

impl Aes {
    pub fn new(password: &[u8], salt: &[u8], strength: u8) -> Result<Self> {
        let bad = || Error::Unsupported("zip aes".into());
        let k = 8 + strength as usize * 8;
        let mut out = [0u8; 66];
        let out = out.get_mut(..2 * k + VERIFY_LEN).ok_or_else(bad)?;
        pbkdf2::pbkdf2_hmac::<Sha1>(password, salt, ROUNDS, out);
        let mut iv = [0u8; 16];
        iv[0] = 1;
        let key = &out[..k];
        let cipher = match strength {
            1 => Cipher::A128(Ctr::new_from_slices(key, &iv).map_err(|_| bad())?),
            2 => Cipher::A192(Ctr::new_from_slices(key, &iv).map_err(|_| bad())?),
            3 => Cipher::A256(Ctr::new_from_slices(key, &iv).map_err(|_| bad())?),
            _ => return Err(bad()),
        };
        let mac = <Hmac<Sha1> as Mac>::new_from_slice(&out[k..2 * k]).map_err(|_| bad())?;
        Ok(Self { cipher, mac, verify: [out[2 * k], out[2 * k + 1]] })
    }

    fn stream(&mut self, buf: &mut [u8]) {
        match &mut self.cipher {
            Cipher::A128(c) => c.apply_keystream(buf),
            Cipher::A192(c) => c.apply_keystream(buf),
            Cipher::A256(c) => c.apply_keystream(buf),
        }
    }

    pub fn encrypt(&mut self, buf: &mut [u8]) {
        self.stream(buf);
        self.mac.update(buf);
    }

    fn decrypt(&mut self, buf: &mut [u8]) {
        self.mac.update(buf);
        self.stream(buf);
    }

    pub fn tag(self) -> [u8; TAG_LEN as usize] {
        let mut t = [0; TAG_LEN as usize];
        t.copy_from_slice(&self.mac.finalize().into_bytes()[..TAG_LEN as usize]);
        t
    }
}

/// 암호문을 읽어 평문을 내고, 끝에서 인증 코드를 확인한다.
pub struct AesReader<R> {
    inner: R,
    left: u64,
    aes: Option<Aes>,
}

impl<R: Read> AesReader<R> {
    /// `inner`는 솔트와 확인 값 바로 뒤, `left`는 인증 코드를 뺀 암호문 길이다.
    pub fn new(inner: R, left: u64, aes: Aes) -> Self {
        Self { inner, left, aes: Some(aes) }
    }
}

impl<R: Read> Read for AesReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            if let Some(aes) = self.aes.take() {
                let mut t = [0; TAG_LEN as usize];
                self.inner.read_exact(&mut t)?;
                if t != aes.tag() {
                    return Err(carry(Error::Checksum));
                }
            }
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.left) as usize;
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 && want > 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if let Some(a) = &mut self.aes {
            a.decrypt(&mut buf[..n]);
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// PKWARE의 옛 암호. 약하므로 풀기에만 쓴다.
pub struct ZipCrypto(u32, u32, u32);

impl ZipCrypto {
    pub fn new(password: &[u8]) -> Self {
        let mut k = Self(0x1234_5678, 0x2345_6789, 0x3456_7890);
        password.iter().for_each(|b| k.update(*b));
        k
    }

    fn update(&mut self, b: u8) {
        self.0 = crc_byte(self.0, b);
        self.1 = self.1.wrapping_add(self.0 & 0xff).wrapping_mul(134_775_813).wrapping_add(1);
        self.2 = crc_byte(self.2, (self.1 >> 24) as u8);
    }

    pub fn decrypt(&mut self, buf: &mut [u8]) {
        for b in buf {
            let t = self.2 | 2;
            *b ^= (t.wrapping_mul(t ^ 1) >> 8) as u8;
            self.update(*b);
        }
    }

    #[cfg(test)]
    pub fn encrypt(&mut self, buf: &mut [u8]) {
        for b in buf {
            let t = self.2 | 2;
            let c = *b ^ (t.wrapping_mul(t ^ 1) >> 8) as u8;
            self.update(*b);
            *b = c;
        }
    }
}

fn crc_byte(crc: u32, b: u8) -> u32 {
    let mut c = (crc ^ b as u32) & 0xff;
    for _ in 0..8 {
        c = if c & 1 != 0 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 };
    }
    c ^ crc >> 8
}

pub struct ZipCryptoReader<R>(pub R, pub ZipCrypto);

impl<R: Read> Read for ZipCryptoReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.decrypt(&mut buf[..n]);
        Ok(n)
    }
}
