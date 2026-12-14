use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use ironpress::{HtmlConverter, PageSize};
use lopdf::{Dictionary, Document, Object};

// Bump when the PDF renderer, embedded fonts, or ironpress version changes.
// CV data, CSS, template, and CV_TYPE changes invalidate through the HTML hash.
const CACHE_VERSION: u64 = 1;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Convert(#[from] ironpress::IronpressError),
    #[error(transparent)]
    Metadata(#[from] lopdf::Error),
}

pub fn generate(html: &str, author: &str) -> Result<Vec<u8>, Error> {
    let public = laravel::config().app.public_path("");

    let pdf = HtmlConverter::new()
        .base_path(&public)
        .page_size(PageSize::A4)
        .convert(html)?;

    Ok(with_metadata(pdf, author)?)
}

pub async fn generate_cached(dir: &Path, html: &str, author: &str) -> Result<Vec<u8>, Error> {
    let key = cache_key(html, author);
    let path = dir.join(format!("{key}.pdf"));

    if let Ok(pdf) = tokio::fs::read(&path).await
        && pdf.starts_with(b"%PDF")
    {
        return Ok(pdf);
    }

    let pdf = generate(html, author)?;

    if let Err(error) = store(dir, &key, &pdf).await {
        tracing::warn!(%error, "CV PDF cache write failed");
    }

    Ok(pdf)
}

fn cache_key(html: &str, author: &str) -> String {
    let mut hasher = DefaultHasher::new();
    CACHE_VERSION.hash(&mut hasher);
    html.hash(&mut hasher);
    author.hash(&mut hasher);

    format!("{:016x}", hasher.finish())
}

async fn store(dir: &Path, key: &str, pdf: &[u8]) -> std::io::Result<()> {
    tokio::fs::create_dir_all(dir).await?;

    let path = dir.join(format!("{key}.pdf"));
    let temp = dir.join(format!("{key}.{}.{}.tmp", std::process::id(), next_temp_id()));
    tokio::fs::write(&temp, pdf).await?;

    if let Err(error) = tokio::fs::rename(&temp, &path).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(error);
    }

    #[cfg(feature = "standalone")]
    crate::standalone::storage::generated(&path, pdf);
    prune(dir, key).await;

    Ok(())
}

async fn prune(dir: &Path, keep: &str) {
    let keep = format!("{keep}.pdf");
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };

    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let name = name.to_string_lossy();

        if name.ends_with(".pdf") && name.as_ref() != keep.as_str() {
            #[cfg(feature = "standalone")]
            if let Some(config) = crate::config::services::local_config_dir() {
                let _ = crate::standalone::storage::discard(&config, &entry.path());
                continue;
            }
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

fn next_temp_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);

    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn with_metadata(pdf: Vec<u8>, author: &str) -> Result<Vec<u8>, lopdf::Error> {
    let mut document = Document::load_mem(&pdf)?;

    // ironpress has no metadata/tagging API; give URI actions a /NewWindow flag so viewers
    // that honor it open links away from the PDF.
    document.traverse_objects(|object| {
        let Ok(dict) = object.as_dict_mut() else {
            return;
        };
        if dict.get(b"S").and_then(Object::as_name).ok() == Some(b"URI") {
            dict.set("NewWindow", true);
        }
    });

    // A fresh Info dictionary guarantees no generator attributes survive, only the author.
    let mut info = Dictionary::new();
    info.set("Author", text_string(author));
    let info_id = document.add_object(info);
    document.trailer.set("Info", Object::Reference(info_id));

    let mut output = Vec::with_capacity(pdf.len() + 128);
    document.save_to(&mut output)?;

    Ok(output)
}

fn text_string(value: &str) -> Object {
    let mut bytes = vec![0xFE, 0xFF];
    bytes.extend(value.encode_utf16().flat_map(u16::to_be_bytes));

    Object::string_literal(bytes)
}
