use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use sha2::{Digest, Sha256};

use crate::catalog::FileEntry;

pub(crate) fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub(crate) fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn file_manifest_sha256(files: &[FileEntry]) -> String {
    let mut sorted = files.iter().collect::<Vec<_>>();
    sorted.sort_by(|left, right| left.path.cmp(&right.path));

    let mut payload = Vec::new();
    for file in sorted {
        payload.extend_from_slice(file.path.as_bytes());
        payload.push(0);
        payload.extend_from_slice(file.size_bytes.to_string().as_bytes());
        payload.push(0);
        payload.extend_from_slice(file.sha256.as_bytes());
        payload.push(b'\n');
    }
    let mut hasher = Sha256::new();
    hasher.update(payload);
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::{sha256_bytes, sha256_file};

    #[test]
    fn hashes_large_files_without_using_the_call_stack_for_the_buffer() {
        let directory = tempdir().expect("temporary directory should be created");
        let path = directory.path().join("large.bin");
        let bytes = vec![0x5a; 2 * 1024 * 1024];
        fs::write(&path, &bytes).expect("fixture should be written");

        assert_eq!(
            sha256_file(&path).expect("file should hash"),
            sha256_bytes(&bytes)
        );
    }
}
