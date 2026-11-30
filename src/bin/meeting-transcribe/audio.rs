//! ffmpeg/ffprobe helpers, plus small process and filesystem utilities.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Which audio to transcribe.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sel {
    /// Both sides mixed to mono.
    Mix,
    /// One channel of a split recording.
    Channel(usize),
    /// Channel `ch`, turned down ~20 dB whenever channel `side` is louder than -40 dB: removes
    /// the call audio the mic picked up from speakers, but also mutes you while they talk.
    Ducked { ch: usize, side: usize },
}

impl Sel {
    /// Short name for temp/cache files.
    pub fn tag(self) -> String {
        match self {
            Sel::Mix => "mix".into(),
            Sel::Channel(c) => format!("ch{c}"),
            Sel::Ducked { ch, side } => format!("ch{ch}-duck{side}"),
        }
    }

    fn ffmpeg_args(self) -> Vec<String> {
        match self {
            Sel::Mix => vec!["-ac".into(), "1".into()],
            Sel::Channel(c) => vec!["-filter_complex".into(), format!("[0:a]pan=mono|c0=c{c}")],
            Sel::Ducked { ch, side } => vec![
                "-filter_complex".into(),
                format!(
                    "[0:a]pan=mono|c0=c{ch}[main];[0:a]pan=mono|c0=c{side}[side];\
                     [main][side]sidechaincompress=threshold=0.01:ratio=20:attack=5:release=300:knee=1"
                ),
            ],
        }
    }
}

/// 16 kHz mono 16-bit WAV of the selected audio (what Whisper works on).
pub fn to_wav(audio: &Path, sel: Sel, out: &Path) -> Result<()> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(audio)
        .arg("-vn")
        .args(sel.ffmpeg_args())
        .args(["-ar", "16000", "-c:a", "pcm_s16le"])
        .arg(out);
    run(&mut cmd).with_context(|| format!("decoding {}", audio.display()))
}

/// `len` seconds of `wav` from `start`, as 24 kbit/s Opus (~11 MB per hour; accepted by OpenAI,
/// Groq and OpenRouter as .ogg).
pub fn encode_chunk(wav: &Path, start: f64, len: f64, out: &Path) -> Result<()> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-y",
        "-ss",
        &format!("{start:.3}"),
        "-t",
        &format!("{len:.3}"),
        "-i",
    ])
    .arg(wav)
    .args(["-c:a", "libopus", "-b:a", "24k"])
    .arg(out);
    run(&mut cmd).context("encoding an upload chunk")
}

pub fn duration(path: &Path) -> Result<f64> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .context("running ffprobe")?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .with_context(|| format!("can't read the duration of {}", path.display()))
}

/// Runs a command whose stderr we only want on failure.
pub fn run(cmd: &mut Command) -> Result<()> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd
        .output()
        .with_context(|| format!("running {program} (is it installed?)"))?;
    if !out.status.success() {
        bail!(
            "{program} failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// First of `names` found on PATH.
pub fn which(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    names.iter().find_map(|name| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
    })
}

/// A private temp directory, removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Result<TempDir> {
        use std::os::unix::fs::DirBuilderExt;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let dir =
            std::env::temp_dir().join(format!("meeting-transcribe-{}-{nanos}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        Ok(TempDir(dir))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Writes `contents` to `dest` via a temp name in the same directory and a rename, so a
/// killed run never leaves a half-written file that looks finished.
pub fn write_atomic(dest: &Path, contents: &[u8]) -> Result<()> {
    let mut tmp = dest.as_os_str().to_owned();
    tmp.push(format!(".partial.{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, contents).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, dest).with_context(|| format!("moving into place: {}", dest.display()))
}

/// Stable 64-bit FNV-1a hash as hex, for lock and cache names.
pub fn hash_hex(parts: &[&str]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for part in parts {
        for b in part.bytes().chain([0u8]) {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    format!("{h:016x}")
}

/// An exclusive flock on `path`, held until dropped. Blocks while another process holds it.
pub struct Lock(#[allow(dead_code)] std::fs::File);

impl Lock {
    pub fn acquire(path: &Path) -> Result<Lock> {
        use std::os::fd::AsRawFd;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("opening lock {}", path.display()))?;
        // SAFETY: flock on a file descriptor we own; released when the file is closed.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            bail!(
                "locking {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            );
        }
        Ok(Lock(file))
    }
}

pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_stable_and_separates_parts() {
        assert_eq!(hash_hex(&["a"]), hash_hex(&["a"]));
        assert_ne!(hash_hex(&["ab", "c"]), hash_hex(&["a", "bc"]));
    }
}
