//! Authenticated, name-bound storage. Applications own key wrapping and freshness.
use super::{Error, LIMIT, Storage, Zeroizing};
use aes_gcm::{AeadInOut, Aes256Gcm, KeyInit};
use hkdf::hmac::{Hmac, Mac};
use sha2::Sha256;

const HEADER: &[u8] = b"ISE1";
const OVERHEAD: usize = 4 + 12 + 16;

/// Authenticated object adapter for one exclusive store. Supply an independent
/// random master key per collection. Never reuse a key across different stores.
///
/// Object counts, lengths, generation numbers and equality within a store remain visible.
pub struct Encrypted<S> {
    inner: S,
    key: Zeroizing<[u8; 32]>,
    names: Zeroizing<[u8; 64]>,
}
impl<S: Storage> Encrypted<S> {
    /// Derive independent encryption and block identification keys.
    /// # Errors
    /// Returns Invalid on derivation failure.
    pub fn new(inner: S, master: &[u8; 32]) -> Result<Self, Error> {
        let hk = hkdf::Hkdf::<Sha256>::new(Some(b"indicis/ISE1"), master);
        let mut key = Zeroizing::new([0; 32]);
        let mut names = Zeroizing::new([0; 64]);
        hk.expand(b"objects", &mut *key)
            .map_err(|_| Error::Invalid)?;
        hk.expand(b"names", &mut *names)
            .map_err(|_| Error::Invalid)?;
        Ok(Self { inner, key, names })
    }
}
impl<S: Storage> Storage for Encrypted<S> {
    fn compact_columns(&self) -> Result<bool, Error> {
        self.inner.compact_columns()
    }
    fn block_row_limit(&self) -> Result<usize, Error> {
        self.inner.block_row_limit()
    }
    fn clear_cache(&self) {
        self.inner.clear_cache();
    }
    fn block_id(&self, bytes: &[u8]) -> String {
        let mut mac = <Hmac<Sha256> as KeyInit>::new((&*self.names).into());
        mac.update(bytes);
        crate::digest_path("block-", &mac.finalize().into_bytes(), "")
    }
    fn list(&self) -> Result<Vec<String>, Error> {
        self.inner.list()
    }
    fn get(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        let raw = self.inner.get(name)?;
        if raw.len() as u64 > LIMIT || raw.len() < OVERHEAD || !raw.starts_with(HEADER) {
            return Err(Error::Invalid);
        }
        let (head, body) = raw.split_at(16);
        let (ciphertext, tag) = body.split_at(body.len() - 16);
        let mut out = Zeroizing::new(ciphertext.to_vec());
        Aes256Gcm::new((&*self.key).into())
            .decrypt_inout_detached(
                head[4..].try_into().map_err(|_| Error::Invalid)?,
                name.as_bytes(),
                out.as_mut_slice().into(),
                tag.try_into().map_err(|_| Error::Invalid)?,
            )
            .map_err(|_| Error::Invalid)?;
        Ok(out)
    }
    fn create(&mut self, name: &str, bytes: &[u8]) -> Result<(), Error> {
        if bytes.len() as u64 > LIMIT - OVERHEAD as u64 {
            return Err(Error::Limit);
        }
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).map_err(|_| Error::Unavailable)?;
        let mut out = Zeroizing::new(Vec::with_capacity(bytes.len() + OVERHEAD));
        out.extend(HEADER);
        out.extend(nonce);
        out.extend(bytes);
        let tag = Aes256Gcm::new((&*self.key).into())
            .encrypt_inout_detached((&nonce).into(), name.as_bytes(), (&mut out[16..]).into())
            .map_err(|_| Error::Invalid)?;
        out.extend_from_slice(&tag);
        self.inner.create(name, &out)
    }
    fn remove(&mut self, name: &str) -> Result<(), Error> {
        self.inner.remove(name)
    }
    fn leased_generations(&self) -> Result<Vec<u64>, Error> {
        self.inner.leased_generations()
    }
    fn retire(&mut self, generations: &[u64], objects: &[String]) -> Result<(), Error> {
        self.inner.retire(generations, objects)
    }
}
