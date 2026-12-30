//! Write-ahead log, snapshots, CRC32 and binary codec for ATLAS records.

use crate::model::{HostSpec, HostState, VmSpec};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const RECORD_MAGIC: u32 = 0x3157_5441; // "ATW1" little endian
pub const SNAP_MAGIC: u32 = 0x534c_5441; // "ATLS"
pub const SNAP_VERSION: u32 = 1;
const FRAME_HEADER: usize = 25; // magic(4)+lsn(8)+txn(8)+kind(1)+len(4)

pub const K_TX_BEGIN: u8 = 1;
pub const K_TX_COMMIT: u8 = 2;
pub const K_TX_ABORT: u8 = 3;
pub const K_HOST_ADD: u8 = 4;
pub const K_HOST_REMOVE: u8 = 5;
pub const K_VM_CREATE: u8 = 6;
pub const K_VM_DELETE: u8 = 7;
pub const K_RESERVE: u8 = 8;
pub const K_RESERVE_COMMIT: u8 = 9;
pub const K_RESERVE_EXPIRE: u8 = 10;
pub const K_MIG_PHASE: u8 = 11;
pub const K_SNAPSHOT: u8 = 12;

pub const PH_PREPARE: u8 = 0;
pub const PH_RESERVE: u8 = 1;
pub const PH_TRANSFER: u8 = 2;
pub const PH_COMMIT: u8 = 3;
pub const PH_CLEANUP: u8 = 4;
pub const PH_ABORT: u8 = 5;

pub fn kind_name(k: u8) -> &'static str {
    match k {
        K_TX_BEGIN => "tx_begin",
        K_TX_COMMIT => "tx_commit",
        K_TX_ABORT => "tx_abort",
        K_HOST_ADD => "host_add",
        K_HOST_REMOVE => "host_remove",
        K_VM_CREATE => "vm_create",
        K_VM_DELETE => "vm_delete",
        K_RESERVE => "reserve",
        K_RESERVE_COMMIT => "reserve_commit",
        K_RESERVE_EXPIRE => "reserve_expire",
        K_MIG_PHASE => "mig_phase",
        K_SNAPSHOT => "snapshot",
        _ => "unknown",
    }
}

fn crc_table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for i in 0..256u32 {
            let mut c = i;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            t[i as usize] = c;
        }
        t
    })
}

pub fn crc32(data: &[u8]) -> u32 {
    let t = crc_table();
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = t[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

// ---------------------------------------------------------------- binary codec

#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Writer {
        Writer { buf: Vec::new() }
    }
    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
    }
}

pub struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Reader<'a> {
        Reader { b, i: 0 }
    }
    pub fn u8(&mut self) -> Option<u8> {
        let v = *self.b.get(self.i)?;
        self.i += 1;
        Some(v)
    }
    pub fn u32(&mut self) -> Option<u32> {
        let v = self.take(4)?;
        Some(u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
    }
    pub fn u64(&mut self) -> Option<u64> {
        let v = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(v);
        Some(u64::from_le_bytes(a))
    }
    pub fn i64(&mut self) -> Option<i64> {
        self.u64().map(|v| v as i64)
    }
    pub fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.i + n > self.b.len() {
            return None;
        }
        let s = &self.b[self.i..self.i + n];
        self.i += n;
        Some(s)
    }
    pub fn str(&mut self) -> Option<String> {
        let n = self.u32()? as usize;
        let b = self.take(n)?;
        Some(String::from_utf8_lossy(b).into_owned())
    }
    pub fn at_end(&self) -> bool {
        self.i >= self.b.len()
    }
}

pub fn put_host_spec(w: &mut Writer, s: &HostSpec) {
    w.u64(s.id);
    w.u32(s.cpus_phys);
    w.u32(s.threads);
    w.u64(s.ram_mb);
    w.u64(s.storage_gb);
    w.u64(s.net_mbps);
    w.u8(s.numa_nodes);
    w.u8(s.gpus);
    w.u64(s.vram_mb);
    w.u32(s.failure_domain);
    w.u32(s.power_idle_w);
    w.u32(s.power_peak_w);
    w.u8(s.state.as_u8());
}

pub fn get_host_spec(r: &mut Reader) -> Option<HostSpec> {
    Some(HostSpec {
        id: r.u64()?,
        cpus_phys: r.u32()?,
        threads: r.u32()?,
        ram_mb: r.u64()?,
        storage_gb: r.u64()?,
        net_mbps: r.u64()?,
        numa_nodes: r.u8()?,
        gpus: r.u8()?,
        vram_mb: r.u64()?,
        failure_domain: r.u32()?,
        power_idle_w: r.u32()?,
        power_peak_w: r.u32()?,
        state: HostState::from_u8(r.u8()?),
    })
}

pub fn put_vm_spec(w: &mut Writer, s: &VmSpec) {
    w.u64(s.id);
    w.u32(s.tenant);
    w.u8(s.priority);
    w.u32(s.cpu_min);
    w.u32(s.cpu_max);
    w.u64(s.ram_min_mb);
    w.u64(s.ram_max_mb);
    w.u64(s.storage_gb);
    w.u64(s.net_mbps);
    w.u8(s.gpus);
    w.u64(s.vram_mb);
    w.u32(s.affinity_group);
    w.u32(s.anti_affinity_group);
    w.u8(if s.numa_strict { 1 } else { 0 });
    w.u8(s.overcommit);
}

pub fn get_vm_spec(r: &mut Reader) -> Option<VmSpec> {
    Some(VmSpec {
        id: r.u64()?,
        tenant: r.u32()?,
        priority: r.u8()?,
        cpu_min: r.u32()?,
        cpu_max: r.u32()?,
        ram_min_mb: r.u64()?,
        ram_max_mb: r.u64()?,
        storage_gb: r.u64()?,
        net_mbps: r.u64()?,
        gpus: r.u8()?,
        vram_mb: r.u64()?,
        affinity_group: r.u32()?,
        anti_affinity_group: r.u32()?,
        numa_strict: r.u8()? != 0,
        overcommit: r.u8()?,
    })
}

// ---------------------------------------------------------------- records

#[derive(Clone, Debug)]
pub struct Record {
    pub lsn: u64,
    pub txn: u64,
    pub kind: u8,
    pub payload: Vec<u8>,
}

impl Record {
    pub fn new(lsn: u64, txn: u64, kind: u8, payload: Vec<u8>) -> Record {
        Record { lsn, txn, kind, payload }
    }
    pub fn frame(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(FRAME_HEADER + self.payload.len() + 4);
        out.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
        out.extend_from_slice(&self.lsn.to_le_bytes());
        out.extend_from_slice(&self.txn.to_le_bytes());
        out.push(self.kind);
        out.extend_from_slice(&(self.payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.payload);
        let c = crc32(&out);
        out.extend_from_slice(&c.to_le_bytes());
        out
    }
}

pub struct ParseOutcome {
    pub records: Vec<Record>,
    pub torn_bytes: usize,
    pub corrupt_records: usize,
    pub crc_fail_lsn: Option<u64>,
}

/// Parses framed records; a truncated tail is counted as torn and a CRC mismatch stops the scan.
pub fn parse_records(bytes: &[u8]) -> ParseOutcome {
    let mut records = Vec::new();
    let mut i = 0usize;
    let mut torn = 0usize;
    let mut corrupt = 0usize;
    let mut crc_fail = None;
    while i < bytes.len() {
        if i + FRAME_HEADER > bytes.len() {
            torn = bytes.len() - i;
            break;
        }
        let magic = u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        if magic != RECORD_MAGIC {
            corrupt += 1;
            torn = bytes.len() - i;
            break;
        }
        let lsn = u64::from_le_bytes(bytes[i + 4..i + 12].try_into().unwrap());
        let txn = u64::from_le_bytes(bytes[i + 12..i + 20].try_into().unwrap());
        let kind = bytes[i + 20];
        let len = u32::from_le_bytes(bytes[i + 21..i + 25].try_into().unwrap()) as usize;
        let need = FRAME_HEADER + len + 4;
        if i + need > bytes.len() {
            torn = bytes.len() - i;
            break;
        }
        let crc_at = i + FRAME_HEADER + len;
        let stored = u32::from_le_bytes(bytes[crc_at..crc_at + 4].try_into().unwrap());
        let calc = crc32(&bytes[i..crc_at]);
        if stored != calc {
            corrupt += 1;
            crc_fail = Some(lsn);
            torn = bytes.len() - i;
            break;
        }
        records.push(Record {
            lsn,
            txn,
            kind,
            payload: bytes[i + FRAME_HEADER..i + FRAME_HEADER + len].to_vec(),
        });
        i += need;
    }
    ParseOutcome { records, torn_bytes: torn, corrupt_records: corrupt, crc_fail_lsn: crc_fail }
}

// ---------------------------------------------------------------- WAL file

pub struct Wal {
    file: File,
    pub path: PathBuf,
    pub appended: u64,
}

impl Wal {
    pub fn open(path: &Path) -> io::Result<Wal> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Wal { file, path: path.to_path_buf(), appended: 0 })
    }

    pub fn append(&mut self, rec: &Record) -> io::Result<()> {
        let frame = rec.frame();
        self.file.write_all(&frame)?;
        self.file.sync_data()?;
        self.appended += 1;
        Ok(())
    }

    pub fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.file.set_len(len)?;
        self.file.seek(SeekFrom::Start(len))?;
        self.file.sync_data()?;
        Ok(())
    }

    pub fn file_len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }
}

pub fn read_file_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let mut f = File::open(path)?;
    let mut b = Vec::new();
    f.read_to_end(&mut b)?;
    Ok(b)
}

// ---------------------------------------------------------------- snapshots

#[derive(Debug)]
pub struct Snapshot {
    pub lsn: u64,
    pub records: Vec<Record>,
}

pub fn write_snapshot(path: &Path, snap: &Snapshot) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut body = Vec::new();
    for r in &snap.records {
        body.extend_from_slice(&r.frame());
    }
    let mut out = Vec::with_capacity(36 + body.len());
    out.extend_from_slice(&SNAP_MAGIC.to_le_bytes());
    out.extend_from_slice(&SNAP_VERSION.to_le_bytes());
    out.extend_from_slice(&snap.lsn.to_le_bytes());
    out.extend_from_slice(&(snap.records.len() as u64).to_le_bytes());
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(&crc32(&body).to_le_bytes());
    out.extend_from_slice(&body);
    let tmp = path.with_extension("tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(&out)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

#[derive(Debug)]
pub enum SnapshotError {
    Io(String),
    Corrupt(String),
}

pub fn read_snapshot(path: &Path) -> Result<Option<Snapshot>, SnapshotError> {
    let bytes = match read_file_bytes(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(SnapshotError::Io(e.to_string())),
    };
    if bytes.len() < 36 {
        return Err(SnapshotError::Corrupt("snapshot too short".into()));
    }
    let magic = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    let ver = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if magic != SNAP_MAGIC || ver != SNAP_VERSION {
        return Err(SnapshotError::Corrupt("bad snapshot header".into()));
    }
    let lsn = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    let count = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
    let body_len = u64::from_le_bytes(bytes[24..32].try_into().unwrap()) as usize;
    let crc = u32::from_le_bytes(bytes[32..36].try_into().unwrap());
    let body = &bytes[36..];
    if body.len() != body_len {
        return Err(SnapshotError::Corrupt("snapshot length mismatch".into()));
    }
    if crc32(body) != crc {
        return Err(SnapshotError::Corrupt("snapshot crc mismatch".into()));
    }
    let parsed = parse_records(body);
    if parsed.torn_bytes > 0 || parsed.corrupt_records > 0 {
        return Err(SnapshotError::Corrupt("snapshot records corrupt".into()));
    }
    if parsed.records.len() as u64 != count {
        return Err(SnapshotError::Corrupt("snapshot record count mismatch".into()));
    }
    Ok(Some(Snapshot { lsn, records: parsed.records }))
}
