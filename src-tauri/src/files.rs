//! File I/O the renderer is allowed to do: confined reads/writes, backup
//! write sessions, streaming attachment encryption and presigned uploads.
//! Ports the `fs:*`, `backup:*`, `crypto:chunk-encrypt-*` and
//! `net:stream-upload` handlers from upstream `main.ts`.
//!
//! Attachment encryption is AES-256-GCM over the whole file with the 16-byte
//! tag appended — the same layout upstream produces. The `aes-gcm` crate has
//! no streaming API, so the stream is built from AES-256-CTR + GHASH exactly
//! as GCM defines it (counter starts at J0+1 for a 96-bit IV).

use crate::primitives::*;
use aes::cipher::{KeyIvInit, StreamCipher};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

type Aes256Ctr = ctr::Ctr32BE<aes::Aes256>;

/// Incremental AES-256-GCM encryptor (96-bit IV).
pub struct GcmStream {
    ctr: Aes256Ctr,
    ghash: ghash::GHash,
    h_block_buf: Vec<u8>,
    len: u64,
    ek_j0: [u8; 16],
}

impl GcmStream {
    pub fn new(key: &[u8; 32], iv: &[u8; 12]) -> Self {
        use aes::cipher::{BlockEncrypt, KeyInit};
        let cipher = aes::Aes256::new(key.into());
        let mut h = [0u8; 16];
        cipher.encrypt_block((&mut h).into());
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(iv);
        j0[15] = 1;
        let mut ek_j0 = j0;
        cipher.encrypt_block((&mut ek_j0).into());
        let mut ctr_iv = j0;
        ctr_iv[15] = 2;
        GcmStream {
            ctr: Aes256Ctr::new(key.into(), &ctr_iv.into()),
            ghash: ghash::GHash::new(&h.into()),
            h_block_buf: Vec::with_capacity(16),
            len: 0,
            ek_j0,
        }
    }

    fn absorb(&mut self, mut ct: &[u8]) {
        use ghash::universal_hash::UniversalHash;
        if !self.h_block_buf.is_empty() {
            let take = (16 - self.h_block_buf.len()).min(ct.len());
            self.h_block_buf.extend_from_slice(&ct[..take]);
            ct = &ct[take..];
            if self.h_block_buf.len() == 16 {
                self.ghash.update(&[ghash::Block::clone_from_slice(&self.h_block_buf)]);
                self.h_block_buf.clear();
            }
        }
        let full = ct.len() / 16 * 16;
        if full > 0 {
            let blocks: Vec<ghash::Block> = ct[..full].chunks_exact(16).map(ghash::Block::clone_from_slice).collect();
            self.ghash.update(&blocks);
        }
        self.h_block_buf.extend_from_slice(&ct[full..]);
    }

    /// Encrypt in place.
    pub fn update(&mut self, data: &mut [u8]) {
        self.ctr.apply_keystream(data);
        self.len += data.len() as u64;
        self.absorb(data);
    }

    pub fn finish(mut self) -> [u8; 16] {
        use ghash::universal_hash::UniversalHash;
        if !self.h_block_buf.is_empty() {
            self.ghash.update_padded(&self.h_block_buf);
        }
        let mut len_block = [0u8; 16];
        len_block[8..].copy_from_slice(&(self.len * 8).to_be_bytes());
        self.ghash.update(&[len_block.into()]);
        let mut tag: [u8; 16] = self.ghash.finalize().into();
        for (t, k) in tag.iter_mut().zip(self.ek_j0) {
            *t ^= k;
        }
        tag
    }
}

struct ChunkSession {
    key: [u8; 32],
    iv: [u8; 12],
    gcm: Option<GcmStream>,
    file: tokio::fs::File,
    path: PathBuf,
}

struct BackupSession {
    file: tokio::fs::File,
    tmp: PathBuf,
    final_path: PathBuf,
    fresh: bool,
    pos: u64,
    created: Instant,
}

pub struct Files {
    pub user_data: PathBuf,
    pub temp: PathBuf,
    picked_dirs: Mutex<HashSet<PathBuf>>,
    picked_files: Mutex<HashSet<PathBuf>>,
    temp_outputs: Mutex<HashSet<PathBuf>>,
    chunk: tokio::sync::Mutex<HashMap<String, ChunkSession>>,
    backup: tokio::sync::Mutex<HashMap<String, BackupSession>>,
    http: reqwest::Client,
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| {
        // Not existing yet: canonicalise the parent.
        match (p.parent(), p.file_name()) {
            (Some(dir), Some(name)) => std::fs::canonicalize(dir).map(|d| d.join(name)).unwrap_or_else(|_| p.to_path_buf()),
            _ => p.to_path_buf(),
        }
    })
}

impl Files {
    pub fn new(user_data: PathBuf) -> Self {
        let temp = std::env::temp_dir().join("relined");
        let _ = std::fs::create_dir_all(&temp);
        let picked: HashSet<PathBuf> = std::fs::read(user_data.join("picked-dirs.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<PathBuf>>(&b).ok())
            .unwrap_or_default()
            .into_iter()
            .collect();
        Files {
            user_data,
            temp,
            picked_dirs: Mutex::new(picked),
            picked_files: Mutex::new(HashSet::new()),
            temp_outputs: Mutex::new(HashSet::new()),
            chunk: Default::default(),
            backup: Default::default(),
            http: reqwest::Client::builder()
                .user_agent(concat!("Relined/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("http client"),
        }
    }

    pub fn gif_dir(&self) -> PathBuf {
        self.user_data.join("gifs")
    }
    pub fn sounds_dir(&self) -> PathBuf {
        self.user_data.join("custom-sounds")
    }
    pub fn backup_staging_dir(&self) -> PathBuf {
        self.user_data.join("backup-staging")
    }

    pub fn admit_dir(&self, p: &Path) {
        let mut g = self.picked_dirs.lock();
        g.insert(canon(p));
        let list: Vec<&PathBuf> = g.iter().collect();
        let _ = std::fs::write(self.user_data.join("picked-dirs.json"), serde_json::to_vec(&list).unwrap());
    }
    pub fn admit_file(&self, p: &Path) {
        self.picked_files.lock().insert(canon(p));
    }
    pub fn is_picked_dir(&self, p: &Path) -> bool {
        self.picked_dirs.lock().contains(&canon(p))
    }

    /// Upstream `rendererPath`: only the app's own data, folders the user
    /// picked, and files the user picked/saved are reachable.
    pub fn confine(&self, p: &str) -> Result<PathBuf> {
        if p.is_empty() {
            return Err("Invalid path".into());
        }
        let c = canon(Path::new(p));
        let ud = canon(&self.user_data);
        let ok = c.starts_with(&ud)
            || self.picked_files.lock().contains(&c)
            || self.picked_dirs.lock().iter().any(|d| c.starts_with(d));
        if ok {
            Ok(c)
        } else {
            Err(format!("Path is outside the folders Relined may access: {p}"))
        }
    }

    pub fn safe_gif_path(&self, id: &str) -> Result<PathBuf> {
        if id.is_empty() || id.len() > 128 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err("Invalid gif id".into());
        }
        Ok(self.gif_dir().join(format!("{id}.enc")))
    }

    // ── Chunked encryption (renderer streams File bytes in) ─────────────────

    pub async fn chunk_begin(&self) -> Result<String> {
        let key = random::<32>();
        let iv = random::<12>();
        let path = self.temp.join(format!("cl-enc-{}", hex::encode(random::<8>())));
        let file = tokio::fs::File::create(&path).await.map_err(|e| e.to_string())?;
        let id = hex::encode(random::<16>());
        self.chunk
            .lock()
            .await
            .insert(id.clone(), ChunkSession { key, iv, gcm: Some(GcmStream::new(&key, &iv)), file, path });
        Ok(id)
    }

    pub async fn chunk_write(&self, id: &str, mut data: Vec<u8>) -> Result<()> {
        let mut g = self.chunk.lock().await;
        let s = g.get_mut(id).ok_or_else(|| format!("No chunk-encrypt session: {id}"))?;
        s.gcm.as_mut().unwrap().update(&mut data);
        s.file.write_all(&data).await.map_err(|e| e.to_string())
    }

    pub async fn chunk_end(&self, id: &str) -> Result<serde_json::Value> {
        let mut s = self.chunk.lock().await.remove(id).ok_or_else(|| format!("No chunk-encrypt session: {id}"))?;
        let tag = s.gcm.take().unwrap().finish();
        s.file.write_all(&tag).await.map_err(|e| e.to_string())?;
        s.file.flush().await.map_err(|e| e.to_string())?;
        let size = s.file.metadata().await.map_err(|e| e.to_string())?.len();
        self.temp_outputs.lock().insert(s.path.clone());
        Ok(serde_json::json!({
            "tempPath": s.path, "keyB64": b64(s.key), "ivB64": b64(s.iv), "encryptedSize": size,
        }))
    }

    pub async fn chunk_abort(&self, id: &str) {
        if let Some(s) = self.chunk.lock().await.remove(id) {
            drop(s.file);
            let _ = tokio::fs::remove_file(&s.path).await;
        }
    }

    /// Encrypt a picked file to temp, emitting progress through `progress`.
    pub async fn encrypt_to_temp(&self, file_path: &str, progress: impl Fn(u64, u64)) -> Result<serde_json::Value> {
        let src = canon(Path::new(file_path));
        if !self.picked_files.lock().contains(&src) {
            return Err("File was not picked by the user".into());
        }
        let key = random::<32>();
        let iv = random::<12>();
        let mut gcm = GcmStream::new(&key, &iv);
        let mut input = tokio::fs::File::open(&src).await.map_err(|e| e.to_string())?;
        let total = input.metadata().await.map_err(|e| e.to_string())?.len();
        let out_path = self.temp.join(format!("cl-enc-{}", hex::encode(random::<8>())));
        let mut out = tokio::io::BufWriter::with_capacity(1 << 20, tokio::fs::File::create(&out_path).await.map_err(|e| e.to_string())?);
        let mut buf = vec![0u8; 4 << 20];
        let mut done = 0u64;
        loop {
            let n = input.read(&mut buf).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            gcm.update(&mut buf[..n]);
            out.write_all(&buf[..n]).await.map_err(|e| e.to_string())?;
            done += n as u64;
            progress(done, total);
        }
        out.write_all(&gcm.finish()).await.map_err(|e| e.to_string())?;
        out.flush().await.map_err(|e| e.to_string())?;
        let size = tokio::fs::metadata(&out_path).await.map_err(|e| e.to_string())?.len();
        self.temp_outputs.lock().insert(out_path.clone());
        Ok(serde_json::json!({ "tempPath": out_path, "keyB64": b64(key), "ivB64": b64(iv), "encryptedSize": size }))
    }

    /// PUT an encrypted temp file to a presigned URL on the Cipherline media host.
    pub async fn stream_upload(
        &self,
        url: &str,
        file_path: &str,
        content_type: &str,
        size: u64,
        progress: impl Fn(u64, u64) + Send + Sync + 'static,
    ) -> Result<()> {
        let path = PathBuf::from(file_path);
        if !self.temp_outputs.lock().contains(&path) {
            return Err("Refusing to upload a file Relined did not encrypt".into());
        }
        let parsed = url::Url::parse(url).map_err(|_| "Invalid upload URL".to_string())?;
        let host_ok = parsed.scheme() == "https"
            && parsed.host_str().is_some_and(|h| h == "cipherline.chat" || h.ends_with(".cipherline.chat"));
        if !host_ok {
            return Err("Refusing to upload to a host that is not the Cipherline media host".into());
        }
        let file = tokio::fs::File::open(&path).await.map_err(|e| e.to_string())?;
        if file.metadata().await.map_err(|e| e.to_string())?.len() != size {
            return Err("Upload size does not match the file".into());
        }
        let mut sent = 0u64;
        let stream = tokio_util::io::ReaderStream::with_capacity(file, 1 << 20);
        let stream = futures_util::StreamExt::inspect(stream, move |chunk| {
            if let Ok(c) = chunk {
                sent += c.len() as u64;
                progress(sent, size);
            }
        });
        let res = self
            .http
            .put(parsed)
            .header("Content-Type", content_type)
            .header("Content-Length", size)
            .body(reqwest::Body::wrap_stream(stream))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if res.status().as_u16() >= 400 {
            return Err(format!("Upload failed: HTTP {}", res.status().as_u16()));
        }
        Ok(())
    }

    pub async fn fetch_binary(&self, url: &str) -> Result<Vec<u8>> {
        let parsed = url::Url::parse(url).map_err(|_| "Invalid URL".to_string())?;
        if parsed.scheme() != "https" {
            return Err("Only https images can be fetched".into());
        }
        let res = self.http.get(parsed).send().await.map_err(|e| e.to_string())?;
        if !res.status().is_success() {
            return Err(format!("HTTP {}", res.status().as_u16()));
        }
        let bytes = res.bytes().await.map_err(|e| e.to_string())?;
        if bytes.len() > 25 * 1024 * 1024 {
            return Err("Image too large".into());
        }
        Ok(bytes.to_vec())
    }

    // ── Backup write sessions ──────────────────────────────────────────────

    pub async fn backup_begin(&self, dir: &str, filename: &str, mode: &str) -> Result<serde_json::Value> {
        if filename.contains(['/', '\\']) || filename.contains("..") || !filename.ends_with(".enc") {
            return Err("Invalid backup filename — must end in .enc with no path separators".into());
        }
        let d = self.confine(dir)?;
        if !tokio::fs::metadata(&d).await.map(|m| m.is_dir()).unwrap_or(false) {
            return Err(format!("Backup directory does not exist: {dir}"));
        }
        let mut g = self.backup.lock().await;
        g.retain(|_, s| s.created.elapsed().as_secs() < 6 * 3600);
        let final_path = d.join(filename);
        let id = uuid::Uuid::new_v4().to_string();
        let (file, tmp, fresh, pos) = if mode == "update" {
            let f = tokio::fs::OpenOptions::new().read(true).write(true).open(&final_path).await.map_err(|e| e.to_string())?;
            let size = f.metadata().await.map_err(|e| e.to_string())?.len();
            (f, final_path.clone(), false, size)
        } else {
            let tmp = PathBuf::from(format!("{}.partial", final_path.display()));
            (tokio::fs::File::create(&tmp).await.map_err(|e| e.to_string())?, tmp, true, 0)
        };
        g.insert(id.clone(), BackupSession { file, tmp, final_path, fresh, pos, created: Instant::now() });
        Ok(serde_json::json!({ "sessionId": id, "size": pos }))
    }

    pub async fn backup_append(&self, id: &str, data: &[u8]) -> Result<()> {
        let mut g = self.backup.lock().await;
        let s = g.get_mut(id).ok_or("Unknown backup session")?;
        s.file.seek(std::io::SeekFrom::Start(s.pos)).await.map_err(|e| e.to_string())?;
        s.file.write_all(data).await.map_err(|e| e.to_string())?;
        s.pos += data.len() as u64;
        Ok(())
    }

    pub async fn backup_write_at(&self, id: &str, offset: u64, data: &[u8]) -> Result<()> {
        let mut g = self.backup.lock().await;
        let s = g.get_mut(id).ok_or("Unknown backup session")?;
        if offset + data.len() as u64 > s.pos {
            return Err("write-at outside written range".into());
        }
        s.file.sync_data().await.map_err(|e| e.to_string())?;
        s.file.seek(std::io::SeekFrom::Start(offset)).await.map_err(|e| e.to_string())?;
        s.file.write_all(data).await.map_err(|e| e.to_string())
    }

    pub async fn backup_commit(&self, id: &str) -> Result<serde_json::Value> {
        let s = self.backup.lock().await.remove(id).ok_or("Unknown backup session")?;
        s.file.sync_all().await.map_err(|e| e.to_string())?;
        drop(s.file);
        if s.fresh {
            tokio::fs::rename(&s.tmp, &s.final_path).await.map_err(|e| e.to_string())?;
        }
        let size = tokio::fs::metadata(&s.final_path).await.map_err(|e| e.to_string())?.len();
        Ok(serde_json::json!({ "path": s.final_path, "size": size }))
    }

    pub async fn backup_abort(&self, id: &str) {
        if let Some(s) = self.backup.lock().await.remove(id) {
            drop(s.file);
            if s.fresh {
                let _ = tokio::fs::remove_file(&s.tmp).await;
            }
        }
    }

    pub async fn read_range(&self, path: &str, offset: u64, len: u64) -> Result<Vec<u8>> {
        if len > 256 * 1024 * 1024 {
            return Err("Invalid read range".into());
        }
        let p = self.confine(path)?;
        let mut f = tokio::fs::File::open(&p).await.map_err(|e| e.to_string())?;
        f.seek(std::io::SeekFrom::Start(offset)).await.map_err(|e| e.to_string())?;
        let mut buf = Vec::with_capacity(len as usize);
        f.take(len).read_to_end(&mut buf).await.map_err(|e| e.to_string())?;
        Ok(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_gcm_matches_one_shot() {
        let key = [5u8; 32];
        let iv = [6u8; 12];
        for len in [0usize, 1, 15, 16, 17, 100, 4099] {
            let pt: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let expect = gcm_seal_with_iv(&key, &iv, &pt, &[]);
            let mut s = GcmStream::new(&key, &iv);
            let mut out = Vec::new();
            for chunk in pt.chunks(7) {
                let mut c = chunk.to_vec();
                s.update(&mut c);
                out.extend(c);
            }
            out.extend(s.finish());
            assert_eq!(out, expect, "len {len}");
        }
    }

    /// Throughput check: `cargo test --release gcm_throughput -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn gcm_throughput() {
        let key = [5u8; 32];
        let iv = [6u8; 12];
        let mut buf = vec![7u8; 64 << 20];
        let t = Instant::now();
        let mut s = GcmStream::new(&key, &iv);
        for c in buf.chunks_mut(4 << 20) {
            s.update(c);
        }
        std::hint::black_box(s.finish());
        let stream = t.elapsed();
        let t = Instant::now();
        std::hint::black_box(gcm_seal_with_iv(&key, &iv, &buf[..16 << 20], &[]));
        let one_shot = t.elapsed() * 4;
        let mbps = |d: std::time::Duration| 64.0 / d.as_secs_f64();
        println!("streaming GCM: {:.0} MB/s, one-shot GCM: {:.0} MB/s", mbps(stream), mbps(one_shot));
    }
}
