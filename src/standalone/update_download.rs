use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures::{Stream, TryStreamExt};
use laravel::http::client::{self, reqwest};
use sha2::{Digest, Sha256};

use super::updates::{self, Failure, Stage, Target};
use super::{restore, storage};

const MAX_SUMS: usize = 64 * 1024;
const MAX_ASSET: u64 = 512 * 1024 * 1024;
const MAX_EXPANDED: u64 = 1024 * 1024 * 1024;
const MAC_EXE: &str = "CV.app/Contents/MacOS/cv-rust";
const MAC_FILES: [&str; 5] = [
    MAC_EXE,
    "CV.app/Contents/Info.plist",
    "CV.app/Contents/Resources/CV.icns",
    "CV.app/Contents/Resources/LICENSE.md",
    "CV.app/Contents/Resources/THIRD_PARTY_NOTICES.md",
];
const SIGNATURE: &str = "CV.app/Contents/_CodeSignature/CodeResources";

pub fn install_unit(exe: &Path, target: Target) -> Result<PathBuf, Failure> {
    let exe = storage::checked(exe).map_err(|_| Failure::Location)?;
    if !exe.is_file() {
        return Err(Failure::Location);
    }
    if !target.is_mac() {
        return Ok(exe);
    }
    if !exe.ends_with(MAC_EXE) {
        return Err(Failure::Location);
    }
    exe.ancestors().nth(3).map(Path::to_owned).ok_or(Failure::Location)
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn stage_dir(exe: &Path, target: Target, id: &str) -> Result<PathBuf, Failure> {
    if !valid_id(id) {
        return Err(Failure::Location);
    }
    let dir = install_unit(exe, target)?.with_file_name(format!(".cv-update-{id}"));
    storage::checked(&dir).map_err(|_| Failure::Location)
}

pub async fn prepare(
    exe: &Path,
    slug: &str,
    target: Target,
    version: &str,
    id: &str,
    progress: impl FnMut(u64, Option<u64>) -> Result<(), Failure>,
) -> Result<Stage, Failure> {
    let current = updates::current_version().ok_or(Failure::Check)?;
    let notice = updates::canonical_notice(version, slug, &current, target).ok_or(Failure::Check)?;
    let dir = stage_dir(exe, target, id)?;
    storage::private_dir(&dir).map_err(|_| Failure::Location)?;
    let identity = match stage_identity(&dir) {
        Ok(identity) => identity,
        Err(error) => {
            let _ = fs::remove_dir_all(&dir);
            return Err(error);
        }
    };

    let deadline = Instant::now() + Duration::from_secs(15 * 60);
    let result = tokio::time::timeout_at(deadline.into(), async {
        let (base, _) = notice.download_url.rsplit_once('/').ok_or(Failure::Check)?;
        let response = fetch(format!("{base}/SHA256SUMS")).await?;
        let length = content_length(&response, MAX_SUMS as u64)?;
        let (sums, complete) = updates::read_bounded(response.chunks(), MAX_SUMS, deadline).await;
        if !complete || length.is_some_and(|n| n != sums.len() as u64) {
            return Err(Failure::Network);
        }
        let sha256 = expected_digest(&sums, target)?;

        let response = fetch(notice.download_url).await?;
        stage_intact(&dir, identity)?;
        let total = content_length(&response, MAX_ASSET)?;
        if let Some(bytes) = total {
            restore::ensure_staging_space(&dir, bytes).map_err(|_| Failure::Location)?;
        }
        let partial = dir.join("asset.part");
        let mut file = File::create_new(&partial).map_err(|_| Failure::Location)?;
        write_asset(response.chunks(), &mut file, total, sha256, progress).await?;
        finish_file(file, asset_mode(target))?;
        stage_intact(&dir, identity)?;
        fs::rename(partial, dir.join("asset")).map_err(|_| Failure::Location)?;
        stage_intact(&dir, identity)?;
        if target.is_mac() {
            bundle(&dir, true)?;
        }
        Ok(Stage {
            id: id.to_owned(),
            version: notice.version,
            asset: target.asset_name().to_owned(),
            sha256,
        })
    })
    .await
    .unwrap_or(Err(Failure::Network));
    if result.is_err() && stage_intact(&dir, identity).is_ok() {
        let _ = fs::remove_dir_all(&dir);
    }
    result
}

#[cfg(unix)]
type DirIdentity = (u64, u64);
#[cfg(not(unix))]
type DirIdentity = ();

fn stage_identity(dir: &Path) -> Result<DirIdentity, Failure> {
    let meta = fs::symlink_metadata(dir).map_err(|_| Failure::Location)?;
    if !meta.is_dir() {
        return Err(Failure::Location);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    Ok(())
}

fn stage_intact(dir: &Path, identity: DirIdentity) -> Result<(), Failure> {
    if storage::checked(dir).map_err(|_| Failure::Location)? != dir {
        return Err(Failure::Location);
    }
    let meta = fs::symlink_metadata(dir).map_err(|_| Failure::Location)?;
    if !meta.is_dir() {
        return Err(Failure::Location);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (meta.dev(), meta.ino()) != identity {
            return Err(Failure::Location);
        }
    }
    #[cfg(not(unix))]
    let _ = identity;
    Ok(())
}

async fn fetch(mut url: String) -> Result<client::StreamedResponse, Failure> {
    let mut redirected = false;
    loop {
        let response = client::get(&url)
            .redact_url()
            .timeout(Duration::from_secs(30))
            .configure_transport(|transport| transport.redirect(reqwest::redirect::Policy::none()))
            .stream()
            .await
            .map_err(|_| Failure::Network)?;
        if response.url() != url {
            return Err(Failure::Network);
        }
        if response.status() == 200 {
            return Ok(response);
        }
        if redirected || !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Err(Failure::Network);
        }
        let cdn = response
            .header("Location")
            .and_then(|value| url::Url::parse(value).ok())
            .filter(allowed_cdn)
            .ok_or(Failure::Network)?;
        url = cdn.into();
        redirected = true;
    }
}

fn content_length(response: &client::StreamedResponse, cap: u64) -> Result<Option<u64>, Failure> {
    let mut values = response.headers().get_all("Content-Length").iter();
    let Some(value) = values.next() else { return Ok(None) };
    let length = value
        .to_str()
        .ok()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or(Failure::Network)?;
    if values.next().is_some() || length > cap {
        return Err(Failure::Integrity);
    }
    Ok(Some(length))
}

async fn write_asset<B: AsRef<[u8]>, E>(
    mut chunks: impl Stream<Item = Result<B, E>> + Unpin,
    file: &mut File,
    total: Option<u64>,
    expected: [u8; 32],
    mut progress: impl FnMut(u64, Option<u64>) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let mut hash = Sha256::new();
    let mut received = 0;
    let mut last = Instant::now();
    while let Some(chunk) = chunks.try_next().await.map_err(|_| Failure::Network)? {
        let bytes = chunk.as_ref();
        received += bytes.len() as u64;
        if received > MAX_ASSET || total.is_some_and(|n| received > n) {
            return Err(Failure::Integrity);
        }
        file.write_all(bytes).map_err(|_| Failure::Location)?;
        hash.update(bytes);
        if last.elapsed() >= Duration::from_secs(1) {
            progress(received, total)?;
            last = Instant::now();
        }
    }
    if received == 0 || total.is_some_and(|n| n != received) || hash.finalize()[..] != expected {
        return Err(Failure::Integrity);
    }
    progress(received, total)
}

pub fn expected_digest(sums: &[u8], target: Target) -> Result<[u8; 32], Failure> {
    let mut remaining = HashSet::from(Target::ALL.map(Target::asset_name));
    let mut expected = None;
    for line in std::str::from_utf8(sums).map_err(|_| Failure::Integrity)?.lines() {
        let (hash, name) = line.split_once("  ").ok_or(Failure::Integrity)?;
        if !remaining.remove(name) || hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(Failure::Integrity);
        }
        if name == target.asset_name() {
            expected = Some(hash);
        }
    }

    let hash = expected.ok_or(Failure::Integrity)?;
    let mut digest = [0; 32];
    for (i, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hash[i * 2..i * 2 + 2], 16).map_err(|_| Failure::Integrity)?;
    }
    Ok(digest)
}

pub fn allowed_cdn(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("release-assets.githubusercontent.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

pub fn verify_staged(exe: &Path, target: Target, stage: &Stage) -> Result<PathBuf, Failure> {
    let current = updates::current_version().ok_or(Failure::Check)?;
    if stage.asset != target.asset_name() || !updates::newer_stable(&stage.version, &current) {
        return Err(Failure::Integrity);
    }
    let dir = stage_dir(exe, target, &stage.id)?;
    let asset = dir.join("asset");
    verify_file(&asset, stage.sha256, MAX_ASSET, asset_mode(target))?;
    if target.is_mac() {
        return bundle(&dir, false);
    }
    Ok(asset)
}

fn asset_mode(target: Target) -> Option<u32> {
    matches!(target, Target::LinuxX64 | Target::LinuxArm64).then_some(0o755)
}

fn finish_file(file: File, _mode: Option<u32>) -> Result<(), Failure> {
    #[cfg(unix)]
    if let Some(mode) = _mode {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|_| Failure::Location)?;
    }
    file.sync_all().map_err(|_| Failure::Location)
}

fn verify_file(path: &Path, expected: [u8; 32], limit: u64, _mode: Option<u32>) -> Result<(), Failure> {
    storage::checked(path).map_err(|_| Failure::Location)?;
    let meta = fs::symlink_metadata(path).map_err(|_| Failure::Location)?;
    if !meta.is_file() || meta.len() > limit {
        return Err(Failure::Integrity);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 || _mode.is_some_and(|mode| meta.mode() & 0o7777 != mode) {
            return Err(Failure::Integrity);
        }
    }
    if storage::digest(path).map_err(|_| Failure::Location)? != expected {
        return Err(Failure::Integrity);
    }
    Ok(())
}

fn bundle(dir: &Path, extract: bool) -> Result<PathBuf, Failure> {
    let asset = dir.join("asset");
    storage::checked(&asset).map_err(|_| Failure::Location)?;
    let file = File::open(&asset).map_err(|_| Failure::Location)?;
    let (file, count) = validate_zip(file)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| Failure::Package)?;
    let signature = (count == 6).then_some(SIGNATURE);
    if zip.len() != count {
        return Err(Failure::Package);
    }

    let mut remaining = MAX_EXPANDED;
    let mut files = Vec::new();
    for name in MAC_FILES.into_iter().chain(signature) {
        let entry = zip.by_name(name).map_err(|_| Failure::Package)?;
        let kind = entry.unix_mode().unwrap_or_default() & 0o170000;
        let size = entry.size();
        if entry.name_raw() != name.as_bytes() || !matches!(kind, 0 | 0o100000) || size > remaining {
            return Err(Failure::Package);
        }
        let path = dir.join(name);
        let mode = Some(if name == MAC_EXE { 0o755 } else { 0o644 });
        let copied = if extract {
            storage::checked(&path).map_err(|_| Failure::Location)?;
            fs::create_dir_all(path.parent().ok_or(Failure::Location)?).map_err(|_| Failure::Location)?;
            let mut output = File::create_new(&path).map_err(|_| Failure::Location)?;
            let copied = copy_member(entry, &mut output, &mut remaining)?;
            finish_file(output, mode)?;
            copied
        } else {
            let mut hash = Sha256::new();
            let copied = copy_member(entry, &mut hash, &mut remaining)?;
            verify_file(&path, hash.finalize().into(), size, mode)?;
            files.push(path);
            copied
        };
        if copied != size {
            return Err(Failure::Package);
        }
    }
    let app = dir.join("CV.app");
    if !extract {
        check_tree(&app, &files)?;
    }
    Ok(app)
}

fn validate_zip(mut file: File) -> Result<(File, usize), Failure> {
    let size = file.metadata().map_err(|_| Failure::Location)?.len();
    if size < 22 {
        return Err(Failure::Package);
    }
    file.seek(SeekFrom::End(-22)).map_err(|_| Failure::Package)?;
    let mut footer = [0; 22];
    file.read_exact(&mut footer).map_err(|_| Failure::Package)?;
    // package.py writes a comment-free, single-disk ZIP32 archive; reject any variant
    // whose entry count zip 2 might coalesce (duplicate names collapse in its index).
    let disk = u16::from_le_bytes([footer[4], footer[5]]);
    let central_disk = u16::from_le_bytes([footer[6], footer[7]]);
    let here = u16::from_le_bytes([footer[8], footer[9]]);
    let count = u16::from_le_bytes([footer[10], footer[11]]) as usize;
    let central_size = u32::from_le_bytes([footer[12], footer[13], footer[14], footer[15]]) as u64;
    let central_offset = u32::from_le_bytes([footer[16], footer[17], footer[18], footer[19]]) as u64;
    let central_end = central_offset.checked_add(central_size).ok_or(Failure::Package)?;
    if &footer[..4] != b"PK\x05\x06"
        || disk != 0
        || central_disk != 0
        || here as usize != count
        || footer[20..22] != [0, 0]
        || !(5..=6).contains(&count)
        || central_end != size - 22
    {
        return Err(Failure::Package);
    }

    let mut expected: Vec<&str> = MAC_FILES.to_vec();
    if count == 6 {
        expected.push(SIGNATURE);
    }
    let mut seen = HashSet::new();
    let mut position = central_offset;
    for _ in 0..count {
        let header = read_at(&mut file, position, 46)?;
        if &header[..4] != b"PK\x01\x02" {
            return Err(Failure::Package);
        }
        let name_len = u16::from_le_bytes([header[28], header[29]]) as u64;
        let extra_len = u16::from_le_bytes([header[30], header[31]]) as u64;
        let comment_len = u16::from_le_bytes([header[32], header[33]]) as u64;
        let unix_mode = u16::from_le_bytes([header[40], header[41]]);
        if !matches!(unix_mode & 0o170000, 0 | 0o100000) {
            return Err(Failure::Package);
        }
        let local_offset = u32::from_le_bytes([header[42], header[43], header[44], header[45]]) as u64;
        let next = position
            .checked_add(46 + name_len + extra_len + comment_len)
            .ok_or(Failure::Package)?;
        if next > central_end {
            return Err(Failure::Package);
        }
        let name = read_at(&mut file, position + 46, name_len)?;
        let name = expected
            .iter()
            .copied()
            .find(|expected| expected.as_bytes() == name)
            .ok_or(Failure::Package)?;
        if !seen.insert(name) {
            return Err(Failure::Package);
        }

        if local_offset >= central_offset {
            return Err(Failure::Package);
        }
        let local = read_at(&mut file, local_offset, 30)?;
        if &local[..4] != b"PK\x03\x04" || u16::from_le_bytes([local[26], local[27]]) as u64 != name_len {
            return Err(Failure::Package);
        }
        let local_extra_len = u16::from_le_bytes([local[28], local[29]]) as u64;
        let local_end = local_offset
            .checked_add(30 + name_len + local_extra_len)
            .ok_or(Failure::Package)?;
        if local_end > central_offset {
            return Err(Failure::Package);
        }
        let local_name = read_at(&mut file, local_offset + 30, name_len)?;
        if local_name != name.as_bytes() {
            return Err(Failure::Package);
        }
        position = next;
    }
    if position != central_end || seen.len() != expected.len() {
        return Err(Failure::Package);
    }
    Ok((file, count))
}

fn read_at(file: &mut File, offset: u64, len: u64) -> Result<Vec<u8>, Failure> {
    file.seek(SeekFrom::Start(offset)).map_err(|_| Failure::Package)?;
    let mut bytes = vec![0; usize::try_from(len).map_err(|_| Failure::Package)?];
    file.read_exact(&mut bytes).map_err(|_| Failure::Package)?;
    Ok(bytes)
}

fn copy_member(mut input: impl Read, mut output: impl Write, remaining: &mut u64) -> Result<u64, Failure> {
    let before = *remaining;
    let mut buffer = [0; 8192];
    loop {
        let max = usize::try_from((*remaining).saturating_add(1).min(buffer.len() as u64)).unwrap_or(buffer.len());
        let n = input.read(&mut buffer[..max]).map_err(|_| Failure::Package)?;
        if n == 0 {
            return Ok(before - *remaining);
        }
        if n as u64 > *remaining {
            return Err(Failure::Package);
        }
        *remaining -= n as u64;
        output.write_all(&buffer[..n]).map_err(|_| Failure::Location)?;
    }
}

fn check_tree(dir: &Path, files: &[PathBuf]) -> Result<(), Failure> {
    for entry in fs::read_dir(dir).map_err(|_| Failure::Location)? {
        let path = entry.map_err(|_| Failure::Location)?.path();
        if files.contains(&path) {
            continue;
        }
        if !files.iter().any(|file| file.starts_with(&path)) {
            return Err(Failure::Package);
        }
        check_tree(&path, files)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stream_error_is_not_eof_even_after_the_expected_bytes() {
        let hash = Sha256::digest(b"data").into();
        for length in [Some(4), None] {
            let chunks = futures::stream::iter([Ok(b"data"), Err(())]);
            let mut file = tempfile::tempfile().unwrap();
            let result = write_asset(chunks, &mut file, length, hash, |_, _| Ok(())).await;
            assert_eq!(result, Err(Failure::Network));
            assert_eq!(file.metadata().unwrap().len(), 4);
        }
    }

    #[test]
    fn expansion_budget_counts_bytes_read_across_members() {
        let mut remaining = 5;
        let mut output = Vec::new();
        copy_member(&b"abc"[..], &mut output, &mut remaining).unwrap();
        assert_eq!(
            copy_member(&b"def"[..], &mut output, &mut remaining),
            Err(Failure::Package)
        );
        assert!(output.len() <= 5);
    }
}
