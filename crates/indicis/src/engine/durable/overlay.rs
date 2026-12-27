//! Each private root is a cumulative delta against one retained base.
//! Resolve it before any query, access check, posting lookup or maintenance.
use super::{
    Arc, Deserialize, Digest, Error, FileStore, LIMIT, Manifest, Map, Serialize, Sha256, Storage,
    Zeroizing, encode_root, parse_root,
};
use std::{fs, io::Read, path::Path, sync::OnceLock};

pub(super) const BASE: &str = ".indicis-base";
pub(super) const MAGIC: &[u8] = b"IOV1";

pub(super) fn shared(name: &str) -> bool {
    ["range-", "block-", "dir-", "post-", "plist-"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

pub(super) struct Base {
    pub files: FileStore,
    root: OnceLock<Result<Manifest, Error>>,
    pub digest: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    base: String,
    tombstones: Vec<u64>,
    head: Manifest,
}

impl Base {
    pub fn load(path: &Path) -> Result<Option<Arc<Self>>, Error> {
        let dir = path.join(BASE);
        match fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.is_dir() => (),
            _ => return Err(Error::Unavailable),
        }
        let files = FileStore::plain(dir);
        // Even a v4 overlay binds the identity of its retained base. Hash
        // the original bytes without hydrating legacy routing metadata.
        if files.size("root")? > LIMIT {
            return Err(Error::Limit);
        }
        let mut input = fs::File::open(files.path("root")?)
            .map_err(|_| Error::Unavailable)?
            .take(LIMIT + 1);
        let mut digest = Sha256::new();
        let mut buf = vec![0; 65536];
        loop {
            let n = input.read(&mut buf).map_err(|_| Error::Unavailable)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
        }
        if input.limit() == 0 {
            return Err(Error::Limit);
        }
        let digest = crate::digest_path("", &digest.finalize(), "");
        let root = OnceLock::new();
        Ok(Some(Arc::new(Self {
            files,
            root,
            digest,
        })))
    }

    fn legacy(&self) -> Result<&Manifest, Error> {
        self.root
            .get_or_init(|| {
                let bytes = self.files.get("root")?;
                if crate::digest_path("", &Sha256::digest(&bytes), "") != self.digest {
                    return Err(Error::Invalid);
                }
                parse_root(&bytes)
            })
            .as_ref()
            .map_err(|e| *e)
    }

    pub fn delta(&self, bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        let mut head = parse_root(bytes)?;
        // A changed leaf fully replaces its base leaf, including deleted keys.
        // Explicit tombstones suppress leaves emptied by deletion or rerouting.
        let tombstones = if head.version == 1 && self.legacy()?.version == 1 {
            diff(&self.legacy()?.blocks, &mut head.blocks)
        } else if (2..=3).contains(&head.version) && (2..=3).contains(&self.legacy()?.version) {
            diff(&self.legacy()?.directory, &mut head.directory)
        } else {
            // Crossing between inline and paged roots replaces all descriptors.
            Vec::new()
        };
        let mut data = Zeroizing::new(vec![0; 36]);
        data[..4].copy_from_slice(MAGIC);
        serde_json::to_writer(
            &mut *data,
            &Delta {
                base: self.digest.clone(),
                tombstones,
                head,
            },
        )
        .map_err(|_| Error::Invalid)?;
        if data.len() as u64 > LIMIT {
            return Err(Error::Limit);
        }
        let checksum = Sha256::digest(&data[36..]);
        data[4..36].copy_from_slice(&checksum);
        Ok(data)
    }

    pub fn expand(&self, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        let (header, body) = data.split_at_checked(36).ok_or(Error::Invalid)?;
        if &header[..4] != MAGIC || Sha256::digest(body)[..] != header[4..] {
            return Err(Error::Invalid);
        }
        let Delta {
            base,
            tombstones,
            mut head,
        } = serde_json::from_slice(body).map_err(|_| Error::Invalid)?;
        if base != self.digest || tombstones.windows(2).any(|w| w[0] >= w[1]) {
            return Err(Error::Invalid);
        }
        if head.version == 1 && self.legacy()?.version == 1 {
            inherit(&self.legacy()?.blocks, &mut head.blocks, &tombstones)?;
        } else if (2..=3).contains(&head.version) && (2..=3).contains(&self.legacy()?.version) {
            inherit(&self.legacy()?.directory, &mut head.directory, &tombstones)?;
        } else if !tombstones.is_empty() {
            return Err(Error::Invalid);
        }
        encode_root(&head)
    }
}

fn diff<T: Eq>(base: &Map<u64, T>, head: &mut Map<u64, T>) -> Vec<u64> {
    let mut tombstones = Vec::new();
    for (id, value) in base {
        match head.get(id) {
            None => tombstones.push(*id),
            Some(current) if current == value => {
                head.remove(id);
            }
            _ => (),
        }
    }
    tombstones
}

fn inherit<T: Clone>(
    base: &Map<u64, T>,
    head: &mut Map<u64, T>,
    tombstones: &[u64],
) -> Result<(), Error> {
    if tombstones
        .iter()
        .any(|id| !base.contains_key(id) || head.contains_key(id))
    {
        return Err(Error::Invalid);
    }
    for (id, value) in base {
        if tombstones.binary_search(id).is_err() {
            head.entry(*id).or_insert_with(|| value.clone());
        }
    }
    Ok(())
}
