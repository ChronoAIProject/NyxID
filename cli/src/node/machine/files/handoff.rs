use super::*;
use nyxid_machine::handoff::{MAX_FILES, MAX_MANIFEST, Manifest};
use std::ffi::OsStr;

impl Roots {
    pub(crate) fn handoff(
        &self,
        path: &str,
        metadata: &Value,
        input: &mut impl Read,
        limit: u64,
    ) -> Result<()> {
        let path = Path::new(path);
        // Never canonicalize a guest destination through a link, even an
        // in-root one. parent walks from / with O_NOFOLLOW at every step.
        if !path.is_absolute()
            || path.components().any(|c| matches!(c, Component::ParentDir))
            || self.excluded.iter().any(|e| path.starts_with(e))
        {
            bail!("invalid handoff directory");
        }
        let directory = self.open(path, libc::O_RDONLY | libc::O_DIRECTORY)?;
        let parent = directory.as_raw_fd();
        if metadata["probe"] == true {
            // SAFETY: the directory descriptor and literal are live.
            if unsafe { libc::faccessat(parent, c".".as_ptr(), libc::W_OK | libc::X_OK, 0) } != 0 {
                bail!("directory unavailable");
            }
            return Ok(());
        }

        let length = metadata["manifest_len"]
            .as_u64()
            .filter(|n| *n <= MAX_MANIFEST as u64 && *n <= limit)
            .context("invalid manifest length")?;
        let mut bytes = zeroize::Zeroizing::new(vec![0; length as usize]);
        input.read_exact(&mut bytes)?;
        if metadata["manifest_sha256"] != hex::encode(Sha256::digest(&*bytes)) {
            bail!("manifest mismatch");
        }
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        if manifest.files.len() > MAX_FILES
            || manifest.files.iter().any(|file| {
                file.size > nyxid_machine::MAX_ATTACHMENT_UPLOAD_BYTES as u64
                    || file.name.is_empty()
                    || file.name.starts_with('.')
                    || file.name == "manifest.json"
                    || !file
                        .name
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
            })
            || length + manifest.files.iter().map(|f| f.size).sum::<u64>() != limit
        {
            bail!("invalid handoff files");
        }
        let item = manifest.directory();
        let name = cstring(OsStr::new(&item))?;
        // SAFETY: mkdirat is exclusive and the name is a single generated component.
        if unsafe { libc::mkdirat(parent, name.as_ptr(), 0o700) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let child = open_at(
            parent,
            OsStr::new(&item),
            libc::O_RDONLY | libc::O_DIRECTORY,
            0,
        )?;
        let fd = child.as_raw_fd();
        let create = |name: &str| -> Result<File> {
            Ok(File::from(open_at(
                fd,
                OsStr::new(name),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o600,
            )?))
        };
        let mut buffer = zeroize::Zeroizing::new(vec![0; 65536]);
        for file in &manifest.files {
            let mut output = create(&file.name)?;
            let mut remaining = file.size;
            let mut digest = Sha256::new();
            while remaining > 0 {
                let n = (remaining as usize).min(buffer.len());
                input.read_exact(&mut buffer[..n])?;
                digest.update(&buffer[..n]);
                output.write_all(&buffer[..n])?;
                remaining -= n as u64;
            }
            if file.sha256 != hex::encode(digest.finalize()) {
                bail!("handoff digest mismatch");
            }
            output.sync_all()?;
        }
        if input.read(&mut buffer[..1])? != 0 {
            bail!("unexpected handoff bytes");
        }
        let mut pending = create(".manifest")?;
        pending.write_all(&bytes)?;
        pending.sync_all()?;
        // SAFETY: both names are fixed, relative to the pinned new directory.
        // linkat publishes the complete manifest without replacing an entry.
        if unsafe { libc::linkat(fd, c".manifest".as_ptr(), fd, c"manifest.json".as_ptr(), 0) } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        unsafe { libc::unlinkat(fd, c".manifest".as_ptr(), 0) };
        Ok(())
    }
}

#[cfg(test)]
mod tests;
