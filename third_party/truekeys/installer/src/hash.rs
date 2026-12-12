//! SHA-256 of files and byte strings, as lowercase hex.
//!
//! On Windows the system computes it (CNG, `bcrypt.dll`), so the exe carries no SHA-256 code of its
//! own: its round constants are what one generic YARA rule (`SHA256_Constants`) looks for, and some
//! scan bots count any hit against a program. Elsewhere the `sha2` crate does it.

use std::fs;
use std::io::Read;
use std::path::Path;

/// SHA-256 of a file, read in 1 MiB pieces.
pub fn file(path: &Path) -> std::io::Result<String> {
    let mut f = fs::File::open(path)?;
    let mut h = Sha256::new()?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n])?;
    }
    Ok(hex(&h.finish()?))
}

/// SHA-256 of `bytes`.
pub fn bytes(bytes: &[u8]) -> std::io::Result<String> {
    let mut h = Sha256::new()?;
    h.update(bytes)?;
    Ok(hex(&h.finish()?))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(not(windows))]
struct Sha256(sha2::Sha256);

#[cfg(not(windows))]
impl Sha256 {
    fn new() -> std::io::Result<Self> {
        use sha2::Digest;
        Ok(Sha256(sha2::Sha256::new()))
    }
    fn update(&mut self, data: &[u8]) -> std::io::Result<()> {
        use sha2::Digest;
        self.0.update(data);
        Ok(())
    }
    fn finish(self) -> std::io::Result<[u8; 32]> {
        use sha2::Digest;
        Ok(self.0.finalize().into())
    }
}

#[cfg(windows)]
struct Sha256 {
    alg: *mut core::ffi::c_void,
    hash: *mut core::ffi::c_void,
}

#[cfg(windows)]
mod cng {
    use core::ffi::c_void;
    #[link(name = "bcrypt", kind = "raw-dylib")]
    extern "system" {
        pub fn BCryptOpenAlgorithmProvider(alg: *mut *mut c_void, id: *const u16, implementation: *const u16, flags: u32) -> i32;
        pub fn BCryptCloseAlgorithmProvider(alg: *mut c_void, flags: u32) -> i32;
        pub fn BCryptCreateHash(alg: *mut c_void, hash: *mut *mut c_void, object: *mut u8, object_len: u32, secret: *const u8, secret_len: u32, flags: u32) -> i32;
        pub fn BCryptHashData(hash: *mut c_void, input: *const u8, len: u32, flags: u32) -> i32;
        pub fn BCryptFinishHash(hash: *mut c_void, output: *mut u8, len: u32, flags: u32) -> i32;
        pub fn BCryptDestroyHash(hash: *mut c_void) -> i32;
    }
}

#[cfg(windows)]
fn check(status: i32, what: &str) -> std::io::Result<()> {
    if status < 0 {
        return Err(std::io::Error::other(format!("{what} failed (NTSTATUS {:#010x})", status as u32)));
    }
    Ok(())
}

#[cfg(windows)]
impl Sha256 {
    fn new() -> std::io::Result<Self> {
        let id: Vec<u16> = "SHA256\0".encode_utf16().collect();
        let mut s = Sha256 { alg: core::ptr::null_mut(), hash: core::ptr::null_mut() };
        // SAFETY: documented CNG calls; the hash object buffer is left to CNG (Windows 7+), and
        // Drop releases both handles.
        unsafe {
            check(cng::BCryptOpenAlgorithmProvider(&mut s.alg, id.as_ptr(), core::ptr::null(), 0), "BCryptOpenAlgorithmProvider")?;
            check(cng::BCryptCreateHash(s.alg, &mut s.hash, core::ptr::null_mut(), 0, core::ptr::null(), 0, 0), "BCryptCreateHash")?;
        }
        Ok(s)
    }
    fn update(&mut self, data: &[u8]) -> std::io::Result<()> {
        for piece in data.chunks(u32::MAX as usize) {
            // SAFETY: `piece` is valid for its length; the handle is open.
            check(unsafe { cng::BCryptHashData(self.hash, piece.as_ptr(), piece.len() as u32, 0) }, "BCryptHashData")?;
        }
        Ok(())
    }
    fn finish(self) -> std::io::Result<[u8; 32]> {
        let mut out = [0u8; 32];
        // SAFETY: 32 bytes is SHA-256's output size; the handle is open.
        check(unsafe { cng::BCryptFinishHash(self.hash, out.as_mut_ptr(), 32, 0) }, "BCryptFinishHash")?;
        Ok(out)
    }
}

#[cfg(windows)]
impl Drop for Sha256 {
    fn drop(&mut self) {
        // SAFETY: handles from new(), released once.
        unsafe {
            if !self.hash.is_null() {
                cng::BCryptDestroyHash(self.hash);
            }
            if !self.alg.is_null() {
                cng::BCryptCloseAlgorithmProvider(self.alg, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn known_answers() {
        assert_eq!(super::bytes(b"").unwrap(), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(super::bytes(b"abc").unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
