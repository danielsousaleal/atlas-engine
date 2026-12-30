use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const WAL_MAGIC: u32 = 0x4154_4c57;
pub const SNAP_MAGIC: u32 = 0x4154_534e;
pub const WAL_HEADER_LEN: usize = 4 + 1 + 8 + 8 + 4 + 4;
pub const MAX_PAYLOAD_LEN: u32 = 64 * 1024 * 1024;

pub const REC_BEGIN: u8 = 1;
pub const REC_PHASE: u8 = 2;
pub const REC_COMMIT: u8 = 3;
pub const REC_ABORT: u8 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalRecord {
    pub lsn: u64,
    pub tx_id: u64,
    pub kind: u8,
    pub payload: Vec<u8>,
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

pub fn encode_record(rec: &WalRecord) -> Vec<u8> {
    let plen = rec.payload.len() as u32;
    let mut buf = Vec::with_capacity(WAL_HEADER_LEN + rec.payload.len());
    buf.extend_from_slice(&WAL_MAGIC.to_le_bytes());
    buf.push(rec.kind);
    buf.extend_from_slice(&rec.tx_id.to_le_bytes());
    buf.extend_from_slice(&rec.lsn.to_le_bytes());
    buf.extend_from_slice(&plen.to_le_bytes());
    let mut crc_data = Vec::with_capacity(1 + 8 + 8 + 4 + rec.payload.len());
    crc_data.push(rec.kind);
    crc_data.extend_from_slice(&rec.tx_id.to_le_bytes());
    crc_data.extend_from_slice(&rec.lsn.to_le_bytes());
    crc_data.extend_from_slice(&plen.to_le_bytes());
    crc_data.extend_from_slice(&rec.payload);
    let crc = crc32(&crc_data);
    buf.extend_from_slice(&crc.to_le_bytes());
    buf.extend_from_slice(&rec.payload);
    buf
}

#[derive(Debug, Clone, Default)]
pub struct WalScan {
    pub records: Vec<WalRecord>,
    pub valid_len: u64,
    pub total_bytes: u64,
    pub incomplete_tail: bool,
    pub corrupted: bool,
}

pub fn decode_records(bytes: &[u8]) -> WalScan {
    let mut scan = WalScan::default();
    scan.total_bytes = bytes.len() as u64;
    let mut off: usize = 0;
    while off < bytes.len() {
        if bytes.len() - off < 4 {
            scan.incomplete_tail = true;
            break;
        }
        let magic = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
        if magic != WAL_MAGIC {
            scan.corrupted = true;
            break;
        }
        if bytes.len() - off < WAL_HEADER_LEN {
            scan.incomplete_tail = true;
            break;
        }
        let kind = bytes[off + 4];
        let tx_id = u64::from_le_bytes(bytes[off + 5..off + 13].try_into().unwrap());
        let lsn = u64::from_le_bytes(bytes[off + 13..off + 21].try_into().unwrap());
        let plen = u32::from_le_bytes(bytes[off + 21..off + 25].try_into().unwrap());
        let stored_crc = u32::from_le_bytes(bytes[off + 25..off + 29].try_into().unwrap());
        if plen > MAX_PAYLOAD_LEN {
            scan.corrupted = true;
            break;
        }
        let end = off + WAL_HEADER_LEN + plen as usize;
        if end > bytes.len() {
            scan.incomplete_tail = true;
            break;
        }
        let payload = &bytes[off + WAL_HEADER_LEN..end];
        let mut crc_data = Vec::with_capacity(21 + payload.len());
        crc_data.extend_from_slice(&bytes[off + 4..off + 25]);
        crc_data.extend_from_slice(payload);
        let calc = crc32(&crc_data);
        if calc != stored_crc {
            scan.corrupted = true;
            break;
        }
        scan.records.push(WalRecord {
            lsn,
            tx_id,
            kind,
            payload: payload.to_vec(),
        });
        off = end;
        scan.valid_len = off as u64;
    }
    if scan.valid_len == 0 && bytes.is_empty() {
        scan.valid_len = 0;
    }
    scan
}

pub struct Wal {
    file: File,
    pub path: PathBuf,
    pub next_lsn: u64,
}

impl Wal {
    pub fn open(path: &Path) -> io::Result<(Wal, WalScan)> {
        let mut bytes = Vec::new();
        if path.exists() {
            let mut f = File::open(path)?;
            f.read_to_end(&mut bytes)?;
        }
        let scan = decode_records(&bytes);
        if scan.corrupted || scan.incomplete_tail {
            let f = OpenOptions::new().write(true).open(path)?;
            f.set_len(scan.valid_len)?;
            f.sync_all()?;
        }
        let mut file = OpenOptions::new().create(true).read(true).write(true).open(path)?;
        file.seek(SeekFrom::End(0))?;
        let next_lsn = scan.records.iter().map(|r| r.lsn).max().unwrap_or(0) + 1;
        Ok((Wal { file, path: path.to_path_buf(), next_lsn }, scan))
    }

    pub fn append(&mut self, kind: u8, tx_id: u64, payload: &[u8], sync: bool) -> io::Result<u64> {
        let lsn = self.next_lsn;
        let rec = WalRecord { lsn, tx_id, kind, payload: payload.to_vec() };
        let data = encode_record(&rec);
        self.file.write_all(&data)?;
        if sync {
            self.file.sync_data()?;
        }
        self.next_lsn += 1;
        Ok(lsn)
    }

    pub fn sync(&mut self) -> io::Result<()> {
        self.file.sync_data()
    }

    pub fn reset_after_snapshot(&mut self, lsn_floor: u64) -> io::Result<()> {
        if self.next_lsn <= lsn_floor {
            self.next_lsn = lsn_floor + 1;
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct TxAnalysis {
    pub tx_id: u64,
    pub phases: Vec<String>,
    pub committed: bool,
    pub aborted: bool,
    pub commit_lsn: Option<u64>,
    pub commit_payload: Option<Vec<u8>>,
}

pub fn analyze_transactions(records: &[WalRecord]) -> Vec<TxAnalysis> {
    let mut out: Vec<TxAnalysis> = Vec::new();
    for rec in records {
        let idx = match out.iter().position(|t| t.tx_id == rec.tx_id) {
            Some(i) => i,
            None => {
                out.push(TxAnalysis {
                    tx_id: rec.tx_id,
                    phases: Vec::new(),
                    committed: false,
                    aborted: false,
                    commit_lsn: None,
                    commit_payload: None,
                });
                out.len() - 1
            }
        };
        let tx = &mut out[idx];
        match rec.kind {
            REC_PHASE => {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&rec.payload) {
                    if let Some(p) = v.get("phase").and_then(|p| p.as_str()) {
                        tx.phases.push(p.to_string());
                    }
                }
            }
            REC_COMMIT => {
                tx.committed = true;
                tx.commit_lsn = Some(rec.lsn);
                tx.commit_payload = Some(rec.payload.clone());
            }
            REC_ABORT => tx.aborted = true,
            _ => {}
        }
    }
    out
}

#[derive(Debug)]
pub enum SnapshotError {
    Io(io::Error),
    Corrupt(String),
    Version(u32),
    Json(String),
}

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "snapshot io: {}", e),
            Self::Corrupt(s) => write!(f, "snapshot corrupt: {}", s),
            Self::Version(v) => write!(f, "snapshot version {} unsupported", v),
            Self::Json(s) => write!(f, "snapshot json: {}", s),
        }
    }
}
impl std::error::Error for SnapshotError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotInfo {
    pub lsn: u64,
    pub checksum: u32,
    pub size: u64,
}

pub fn write_snapshot<T: Serialize>(path: &Path, lsn: u64, state: &T) -> io::Result<SnapshotInfo> {
    let payload = serde_json::to_vec(state)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let checksum = crc32(&payload);
    let mut buf = Vec::with_capacity(28 + payload.len());
    buf.extend_from_slice(&SNAP_MAGIC.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&lsn.to_le_bytes());
    buf.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    buf.extend_from_slice(&checksum.to_le_bytes());
    buf.extend_from_slice(&payload);
    let tmp = path.with_extension("tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(&buf)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(SnapshotInfo { lsn, checksum, size: buf.len() as u64 })
}

pub fn read_snapshot<T: DeserializeOwned>(path: &Path) -> Result<(u64, T, SnapshotInfo), SnapshotError> {
    let data = std::fs::read(path).map_err(SnapshotError::Io)?;
    if data.len() < 28 {
        return Err(SnapshotError::Corrupt("short header".into()));
    }
    let magic = u32::from_le_bytes(data[0..4].try_into().unwrap());
    if magic != SNAP_MAGIC {
        return Err(SnapshotError::Corrupt("bad magic".into()));
    }
    let version = u32::from_le_bytes(data[4..8].try_into().unwrap());
    if version != 1 {
        return Err(SnapshotError::Version(version));
    }
    let lsn = u64::from_le_bytes(data[8..16].try_into().unwrap());
    let len = u64::from_le_bytes(data[16..24].try_into().unwrap());
    let checksum = u32::from_le_bytes(data[24..28].try_into().unwrap());
    if 28u64.checked_add(len).map(|e| e as usize > data.len()).unwrap_or(true) {
        return Err(SnapshotError::Corrupt("truncated payload".into()));
    }
    let payload = &data[28..28 + len as usize];
    if crc32(payload) != checksum {
        return Err(SnapshotError::Corrupt("checksum mismatch".into()));
    }
    let val: T = serde_json::from_slice(payload).map_err(|e| SnapshotError::Json(e.to_string()))?;
    Ok((lsn, val, SnapshotInfo { lsn, checksum, size: data.len() as u64 }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let p = std::env::temp_dir().join(format!("atlas_wal_{}_{}_{}", tag, std::process::id(), n));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn crc32_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF43926);
    }

    #[test]
    fn record_roundtrip_single() {
        let r = WalRecord { lsn: 7, tx_id: 3, kind: REC_COMMIT, payload: b"hello".to_vec() };
        let enc = encode_record(&r);
        let scan = decode_records(&enc);
        assert!(!scan.corrupted && !scan.incomplete_tail);
        assert_eq!(scan.records, vec![r]);
        assert_eq!(scan.valid_len as usize, enc.len());
    }

    #[test]
    fn record_roundtrip_multiple() {
        let recs = vec![
            WalRecord { lsn: 1, tx_id: 1, kind: REC_BEGIN, payload: b"{}".to_vec() },
            WalRecord { lsn: 2, tx_id: 1, kind: REC_PHASE, payload: br#"{"phase":"prepare"}"#.to_vec() },
            WalRecord { lsn: 3, tx_id: 1, kind: REC_COMMIT, payload: b"{\"x\":1}".to_vec() },
        ];
        let mut buf = Vec::new();
        for r in &recs {
            buf.extend_from_slice(&encode_record(r));
        }
        let scan = decode_records(&buf);
        assert_eq!(scan.records, recs);
        assert_eq!(scan.valid_len, buf.len() as u64);
        assert!(!scan.corrupted && !scan.incomplete_tail);
    }

    #[test]
    fn truncated_tail_detected() {
        let r = WalRecord { lsn: 1, tx_id: 1, kind: REC_COMMIT, payload: b"abcdefghij".to_vec() };
        let enc = encode_record(&r);
        let scan = decode_records(&enc[..enc.len() - 3]);
        assert!(scan.incomplete_tail);
        assert!(!scan.corrupted);
        assert!(scan.records.is_empty());
        assert_eq!(scan.valid_len, 0);
    }

    #[test]
    fn truncated_header_detected() {
        let r = WalRecord { lsn: 1, tx_id: 1, kind: REC_BEGIN, payload: b"".to_vec() };
        let enc = encode_record(&r);
        for cut in [1usize, 3, 4, 10, 28] {
            let scan = decode_records(&enc[..cut]);
            assert!(scan.incomplete_tail || scan.corrupted);
            assert!(scan.records.is_empty());
        }
    }

    #[test]
    fn payload_corruption_stops_at_previous_record() {
        let r1 = WalRecord { lsn: 1, tx_id: 1, kind: REC_BEGIN, payload: b"{}".to_vec() };
        let r2 = WalRecord { lsn: 2, tx_id: 1, kind: REC_COMMIT, payload: b"good-data".to_vec() };
        let mut buf = encode_record(&r1);
        let start2 = buf.len();
        buf.extend_from_slice(&encode_record(&r2));
        buf[start2 + WAL_HEADER_LEN + 2] ^= 0xFF;
        let scan = decode_records(&buf);
        assert!(scan.corrupted);
        assert_eq!(scan.records, vec![r1]);
        assert_eq!(scan.valid_len as usize, start2);
    }

    #[test]
    fn magic_corruption_detected() {
        let r = WalRecord { lsn: 1, tx_id: 1, kind: REC_BEGIN, payload: b"{}".to_vec() };
        let mut enc = encode_record(&r);
        enc[0] ^= 1;
        let scan = decode_records(&enc);
        assert!(scan.corrupted);
        assert!(scan.records.is_empty());
    }

    #[test]
    fn oversized_payload_rejected() {
        let mut enc = encode_record(&WalRecord { lsn: 1, tx_id: 1, kind: REC_BEGIN, payload: vec![] });
        let huge = (MAX_PAYLOAD_LEN + 1).to_le_bytes();
        enc[21..25].copy_from_slice(&huge);
        let scan = decode_records(&enc);
        assert!(scan.corrupted);
    }

    #[test]
    fn wal_append_and_reopen() {
        let dir = temp_dir("append");
        let path = dir.join("wal.log");
        {
            let (mut wal, scan) = Wal::open(&path).unwrap();
            assert!(scan.records.is_empty());
            assert_eq!(wal.next_lsn, 1);
            let l1 = wal.append(REC_BEGIN, 1, b"{}", true).unwrap();
            let l2 = wal.append(REC_COMMIT, 1, b"{\"a\":1}", true).unwrap();
            assert_eq!((l1, l2), (1, 2));
        }
        let (mut wal2, scan2) = Wal::open(&path).unwrap();
        assert_eq!(scan2.records.len(), 2);
        assert_eq!(scan2.records[1].payload, b"{\"a\":1}");
        assert_eq!(wal2.next_lsn, 3);
        wal2.append(REC_BEGIN, 2, b"{}", false).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wal_truncates_incomplete_tail_on_open() {
        let dir = temp_dir("truncate");
        let path = dir.join("wal.log");
        let full = encode_record(&WalRecord { lsn: 1, tx_id: 1, kind: REC_COMMIT, payload: b"{}".to_vec() });
        std::fs::write(&path, &full[..full.len() - 2]).unwrap();
        let (wal, scan) = Wal::open(&path).unwrap();
        assert!(scan.incomplete_tail);
        assert!(scan.records.is_empty());
        assert_eq!(wal.next_lsn, 1);
        assert_eq!(std::fs::read(&path).unwrap().len(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct SnapData {
        x: Vec<u64>,
        name: String,
    }

    fn snap_dir(tag: &str) -> PathBuf {
        temp_dir(tag)
    }

    #[test]
    fn snapshot_roundtrip_and_checksum() {
        let dir = snap_dir("snap");
        let path = dir.join("snapshot.bin");
        let data = SnapData { x: vec![1, 2, 3], name: "atlas".into() };
        let info = write_snapshot(&path, 42, &data).unwrap();
        assert_eq!(info.lsn, 42);
        let (lsn, back, info2) = read_snapshot::<SnapData>(&path).unwrap();
        assert_eq!(lsn, 42);
        assert_eq!(back, data);
        assert_eq!(info2.checksum, info.checksum);
        let mut raw = std::fs::read(&path).unwrap();
        let idx = raw.len() - 5;
        raw[idx] ^= 0x55;
        std::fs::write(&path, &raw).unwrap();
        let e = read_snapshot::<SnapData>(&path).unwrap_err();
        assert!(matches!(e, SnapshotError::Corrupt(_)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn snapshot_bad_magic_and_truncated() {
        let dir = snap_dir("snapbad");
        let path = dir.join("snapshot.bin");
        std::fs::write(&path, b"short").unwrap();
        assert!(matches!(read_snapshot::<SnapData>(&path), Err(SnapshotError::Corrupt(_))));
        let mut raw = Vec::new();
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.extend_from_slice(&0u64.to_le_bytes());
        raw.extend_from_slice(&0u64.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        std::fs::write(&path, raw).unwrap();
        assert!(matches!(read_snapshot::<SnapData>(&path), Err(SnapshotError::Corrupt(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn transaction_analysis_detects_incomplete() {
        let recs = vec![
            WalRecord { lsn: 1, tx_id: 1, kind: REC_BEGIN, payload: b"{}".to_vec() },
            WalRecord { lsn: 2, tx_id: 1, kind: REC_PHASE, payload: br#"{"phase":"prepare"}"#.to_vec() },
            WalRecord { lsn: 3, tx_id: 1, kind: REC_PHASE, payload: br#"{"phase":"reserve"}"#.to_vec() },
            WalRecord { lsn: 4, tx_id: 2, kind: REC_BEGIN, payload: b"{}".to_vec() },
            WalRecord { lsn: 5, tx_id: 2, kind: REC_COMMIT, payload: b"{\"cmd\":\"x\"}".to_vec() },
            WalRecord { lsn: 6, tx_id: 3, kind: REC_ABORT, payload: b"{}".to_vec() },
        ];
        let tx = analyze_transactions(&recs);
        assert_eq!(tx.len(), 3);
        assert!(!tx[0].committed && tx[0].phases == vec!["prepare", "reserve"]);
        assert!(tx[1].committed && tx[1].commit_lsn == Some(5));
        assert!(tx[2].aborted && !tx[2].committed);
    }

    #[test]
    fn transaction_analysis_committed_without_cleanup() {
        let recs = vec![
            WalRecord { lsn: 1, tx_id: 9, kind: REC_BEGIN, payload: b"{}".to_vec() },
            WalRecord { lsn: 2, tx_id: 9, kind: REC_PHASE, payload: br#"{"phase":"transfer"}"#.to_vec() },
            WalRecord { lsn: 3, tx_id: 9, kind: REC_COMMIT, payload: b"{}".to_vec() },
        ];
        let tx = analyze_transactions(&recs);
        assert!(tx[0].committed);
        assert!(!tx[0].phases.iter().any(|p| p == "cleanup"));
    }

    #[test]
    fn random_records_roundtrip_property() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut buf = Vec::new();
        let mut recs = Vec::new();
        for i in 0..200u64 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let len = (state % 64) as usize;
            let payload: Vec<u8> = (0..len).map(|k| (state.wrapping_add(k as u64) & 0xff) as u8).collect();
            let r = WalRecord { lsn: i + 1, tx_id: i / 3 + 1, kind: (i % 4 + 1) as u8, payload };
            buf.extend_from_slice(&encode_record(&r));
            recs.push(r);
        }
        let scan = decode_records(&buf);
        assert_eq!(scan.records, recs);
        let cut = recs.len() / 2;
        let mut partial = Vec::new();
        for r in &recs[..cut] {
            partial.extend_from_slice(&encode_record(r));
        }
        partial.extend_from_slice(&encode_record(&recs[cut])[..10]);
        let scan2 = decode_records(&partial);
        assert_eq!(scan2.records.len(), cut);
        assert!(scan2.incomplete_tail);
    }
}
