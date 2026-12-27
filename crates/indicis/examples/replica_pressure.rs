//! Exercise verified failover against two disposable loopback range servers.
use indicis::{
    CollectionReader, Error, OpenOptions, Record, Request, Residency, Storage, Weights,
    import_stream, pack_snapshot, snapshot_from_ranges_with_budget, snapshot_replicas,
};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

fn serve(path: &Path) -> std::io::Result<()> {
    let data = fs::read(path)?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    println!("{}", listener.local_addr()?);
    for connection in listener.incoming() {
        let mut stream = connection?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut command = [0; 16];
        stream.read_exact(&mut command)?;
        let [pos, len] = command
            .as_chunks::<8>()
            .0
            .first_chunk::<2>()
            .expect("request")
            .map(|v| usize::try_from(u64::from_le_bytes(v)).expect("size"));
        let payload = data
            .get(pos..)
            .and_then(|b| b.get(..len))
            .expect("valid request");
        if path.with_extension("stall").exists() {
            // A connected peer can stop responding without closing the connection.
            std::thread::sleep(Duration::from_millis(2500));
            continue;
        }
        if path.with_extension("truncate").exists() {
            stream.write_all(&payload[..len / 2])?;
        } else if path.with_extension("damage").exists() {
            stream.write_all(&vec![0; len])?;
        } else {
            stream.write_all(payload)?;
        }
    }
    Ok(())
}

struct Server(Child, SocketAddr);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn launch(path: &Path) -> Server {
    let mut child = Command::new(env::current_exe().expect("binary"))
        .arg(path)
        .stdout(Stdio::piped())
        .spawn()
        .expect("server");
    let mut line = String::new();
    BufReader::new(child.stdout.take().expect("pipe"))
        .read_line(&mut line)
        .expect("address");
    Server(child, line.trim().parse().expect("address"))
}

fn provider(addr: SocketAddr, size: u64, cut: Arc<AtomicBool>) -> Result<impl Storage, Error> {
    snapshot_from_ranges_with_budget(size, 1 << 20, move |pos, out| {
        if cut.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        let mut fetch = || -> std::io::Result<()> {
            let timeout = Duration::from_secs(2);
            let mut tcp = TcpStream::connect_timeout(&addr, timeout)?;
            tcp.set_read_timeout(Some(timeout))?;
            tcp.set_write_timeout(Some(timeout))?;
            tcp.write_all(&pos.to_le_bytes())?;
            tcp.write_all(&(out.len() as u64).to_le_bytes())?;
            tcp.read_exact(out)
        };
        fetch().map_err(|_| Error::Unavailable)
    })
}

fn main() -> Result<(), Error> {
    if let Some(path) = env::var_os("INDICIS_REPLICA_FIXTURE") {
        let dir = tempfile::tempdir().expect("store");
        let tmp = tempfile::tempdir().expect("tmp");
        fixture(dir.path(), tmp.path(), Path::new(&path))?;
        return Ok(());
    }
    if let Some(path) = env::args_os().nth(1) {
        return serve(Path::new(&path)).map_err(|_| Error::Unavailable);
    }
    let dir = tempfile::tempdir().expect("store");
    let tmp = tempfile::tempdir().expect("tmp");
    let a = tmp.path().join("a.pack");
    let b = tmp.path().join("b.pack");
    let digest = fixture(dir.path(), tmp.path(), &a)?;
    let size = fs::copy(&a, &b).expect("copy");
    let external = env::var_os("INDICIS_REPLICA_TUNNELS");
    let local = external.is_none().then(|| (launch(&a), launch(&b)));
    let (left, right) = if let Some((first, second)) = &local {
        (first.1, second.1)
    } else {
        let addresses = external
            .as_ref()
            .and_then(|s| s.to_str())
            .and_then(|s| s.split_once(','))
            .ok_or(Error::Invalid)?;
        let parse = |s: &str| {
            s.parse::<SocketAddr>()
                .ok()
                .filter(|a| a.ip().is_loopback())
                .ok_or(Error::Invalid)
        };
        let pair = (parse(addresses.0)?, parse(addresses.1)?);
        if pair.0 == pair.1 {
            return Err(Error::Invalid);
        }
        pair
    };
    let first_cut = Arc::new(AtomicBool::new(false));
    let second_cut = Arc::new(AtomicBool::new(false));
    let store = snapshot_replicas(
        vec![
            provider(left, size, first_cut.clone())?,
            provider(right, size, second_cut.clone())?,
        ],
        1,
        &digest,
    )?;
    let mut reader = CollectionReader::open_snapshot(
        store,
        1,
        OpenOptions {
            residency: Residency::Lazy,
            ..OpenOptions::default()
        },
        |_, _| true,
    )?;
    let mut run = || {
        reader.trim();
        let results = reader.search(&Request::literal("replica"))?;
        assert_eq!(results.total, 512);
        serde_json::to_vec(&results).map_err(|_| Error::Invalid)
    };
    let expected = run()?;
    first_cut.store(true, Ordering::Release);
    assert_eq!(run()?, expected);
    second_cut.store(true, Ordering::Release);
    assert!(run().is_err());
    first_cut.store(false, Ordering::Release);
    assert_eq!(run()?, expected);
    second_cut.store(false, Ordering::Release);
    let Some((first, second)) = local else {
        println!("Both forwarded replicas passed isolation, total outage and recovery");
        return Ok(());
    };
    fs::write(a.with_extension("stall"), []).expect("stall");
    assert_eq!(run()?, expected);
    fs::remove_file(a.with_extension("stall")).expect("resume");
    std::thread::sleep(Duration::from_millis(750));
    first_cut.store(true, Ordering::Release);
    assert_eq!(run()?, expected);
    first_cut.store(false, Ordering::Release);
    fs::write(a.with_extension("truncate"), []).expect("truncate");
    assert_eq!(run()?, expected);
    fs::write(b.with_extension("damage"), []).expect("damage");
    assert!(run().is_err());
    fs::remove_file(a.with_extension("truncate")).expect("recover");
    assert_eq!(run()?, expected);
    drop(first);
    fs::remove_file(b.with_extension("damage")).expect("recover");
    assert_eq!(run()?, expected);
    drop(second);
    assert!(run().is_err());
    println!("Replica truncation, corruption, recovery and process loss passed");
    Ok(())
}

fn fixture(dir: &Path, tmp: &Path, a: &Path) -> Result<String, Error> {
    import_stream(
        dir,
        Weights::default(),
        (0..512).map(|n| Ok(Record::new("n", n.to_string(), "replica"))),
        tmp,
        || false,
    )?;
    Ok(pack_snapshot(dir, a, 1, || false)?.root_digest)
}
