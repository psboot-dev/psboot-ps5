//! A disk image: the zstd stream of a blob, and one partition out of it.
use crate::blob::BlobReader;
use crate::log;
use crate::registry::Blob;
use ps5_platform::gpt;
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder, StreamingDecoder};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::mpsc::sync_channel;
use std::time::Instant;

/// One zstd frame after another.
pub struct Image<'a> {
    pub src: BlobReader<'a>,
    dec: FrameDecoder,
    pub pos: u64,
}

impl<'a> Image<'a> {
    pub fn new(blob: &'a Blob) -> Self {
        Self { src: BlobReader::new(blob), dec: FrameDecoder::new(), pos: 0 }
    }

    pub fn skip(&mut self, n: u64) -> io::Result<()> {
        let got = io::copy(&mut self.by_ref().take(n), &mut io::sink())?;
        if got < n {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }
}

impl Read for Image<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            while self.dec.can_collect() < buf.len() && !self.dec.is_finished() {
                let want = buf.len() - self.dec.can_collect();
                self.dec
                    .decode_blocks(&mut self.src, BlockDecodingStrategy::UptoBytes(want))
                    .map_err(|e| io::Error::other(self.src.failed.clone().unwrap_or_else(|| e.to_string())))?;
            }
            let n = self.dec.read(buf)?;
            if n > 0 || buf.is_empty() {
                self.pos += n as u64;
                return Ok(n);
            }
            if self.src.pos >= self.src.blob.size {
                return Ok(0);
            }
            self.dec
                .reset(&mut self.src)
                .map_err(|e| io::Error::other(self.src.failed.clone().unwrap_or_else(|| e.to_string())))?;
        }
    }
}

/// One zstd frame after another, from a file.
struct Frames<R: BufRead>(Option<StreamingDecoder<R, FrameDecoder>>);

impl<R: BufRead> Frames<R> {
    fn new(mut src: R) -> io::Result<Self> {
        let more = !src.fill_buf()?.is_empty();
        Ok(Self(if more { Some(StreamingDecoder::new(src).map_err(io::Error::other)?) } else { None }))
    }
}

impl<R: BufRead> Read for Frames<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let Some(d) = &mut self.0 else { return Ok(0) };
            let n = d.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            *self = Self::new(self.0.take().unwrap().into_inner())?;
        }
    }
}

/// The blob downloaded to `file` and checked against its digest, then its zstd stream from there: nothing of it
/// is read before the check.
pub fn checked(blob: &Blob, file: &Path) -> Result<impl Read, String> {
    let io = |e: io::Error| format!("{}: {e}", file.display());
    let mut src = BlobReader::new(blob);
    src.show = None;
    let mut f = File::options().read(true).write(true).create(true).truncate(true).open(file).map_err(io)?;
    io::copy(&mut src, &mut f).map_err(|e| src.failed.clone().unwrap_or_else(|| e.to_string()))?;
    src.verify()?;
    f.seek(SeekFrom::Start(0)).map_err(io)?;
    Frames::new(BufReader::new(f)).map_err(io)
}

/// (start, size) in bytes, from the GPT in the image's first MiB.
pub fn partition(start: &[u8], name: &str) -> Result<(u64, u64), String> {
    let table = gpt::in_image(start).ok_or("the image has no GPT")?;
    let e = table.iter().find(|e| e.name == name).ok_or_else(|| format!("the image has no {name} partition"))?;
    if e.first_lba < start.len() as u64 / 512 || e.last_lba < e.first_lba || e.last_lba >= u64::MAX >> 9 {
        return Err(format!("bad {name} entry in the image"));
    }
    Ok((e.first_lba * 512, (e.last_lba - e.first_lba + 1) * 512))
}

/// Writes all but the partition's first MiB, which it returns once the blob is checked.
pub fn write_partition(img: &mut Image, start: u64, size: u64, dev: &File, name: &str) -> Result<Vec<u8>, String> {
    let io = |e: io::Error| format!("download: {e}");
    img.skip(start - img.pos).map_err(io)?;
    let mut head = vec![0; (1u64 << 20).min(size) as usize];
    img.read_exact(&mut head).map_err(io)?;
    // Progress is what is written: the image's free space at the end is
    // GiBs of zeros in the last MiB of the download.
    img.src.show = None;
    let t = Instant::now();
    std::thread::scope(|sc| {
        let (tx, rx) = sync_channel::<(u64, Vec<u8>)>(8);
        let writer = sc.spawn(|| {
            let mut shown = Instant::now();
            for (off, buf) in rx {
                dev.write_all_at(&buf, off).map_err(|e| format!("{name}: write at {off}: {e}"))?;
                if shown.elapsed().as_millis() >= 500 {
                    shown = Instant::now();
                    let done = off + buf.len() as u64;
                    crate::progress(done, size, done as f64 / 1048576.0 / t.elapsed().as_secs_f64().max(0.001));
                }
            }
            Ok::<_, String>(())
        });
        let mut off = head.len() as u64;
        let read = loop {
            if off >= size {
                break io::copy(img, &mut io::sink()).map(|_| ()).map_err(io);
            }
            let mut buf = vec![0; (size - off).min(4 << 20) as usize];
            if let Err(e) = img.read_exact(&mut buf) {
                break Err(io(e));
            }
            let n = buf.len() as u64;
            if tx.send((off, buf)).is_err() {
                break Ok(());
            }
            off += n;
        };
        drop(tx);
        writer.join().unwrap().and(read)
    })?;
    log(&format!("{}; {} MiB written in {:.0} s", img.src.summary(), size >> 20, t.elapsed().as_secs_f64()));
    img.src.verify()?;
    if let Err(e) = dev.sync_all() {
        log(&format!("{name}: fsync: {e}"));
    }
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruzstd::encoding::{CompressionLevel, compress_to_vec};

    #[test]
    fn frames() {
        let (a, b) = (vec![7u8; 300_000], b"the end".to_vec());
        let mut packed = compress_to_vec(&a[..], CompressionLevel::Fastest);
        packed.extend(compress_to_vec(&b[..], CompressionLevel::Fastest));
        let mut out = vec![];
        Frames::new(&packed[..]).unwrap().read_to_end(&mut out).unwrap();
        assert!(out == [a, b].concat());
        assert_eq!(Frames::new(&b""[..]).unwrap().read(&mut [0; 8]).unwrap(), 0);
        assert!(Frames::new(&b"not zstd"[..]).is_err());
    }
}
