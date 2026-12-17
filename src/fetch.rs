//! Fetch Title 26 (Internal Revenue Code) of the US Code as USLM XML.
//!
//! Source: Office of the Law Revision Counsel (OLRC), U.S. House of Representatives,
//! https://uscode.house.gov/download/download.shtml
//!
//! The OLRC publishes each title as a zip of USLM XML at every "release point".
//! This finds the current Title 26 XML zip on the download page, saves it under
//! data/raw/, unpacks the XML, and writes data/raw/SOURCE.json recording the URL,
//! release point, fetch time and SHA-256 so the build is reproducible.
//!
//! If the download page can't be reached, pass --zip with a zip you downloaded
//! yourself from the page above (the "XML" link for Title 26).

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context as _, Result};
use fancy_regex::Regex;
use serde_json::json;
use sha2::{Digest, Sha256};

pub const DOWNLOAD_PAGE: &str = "https://uscode.house.gov/download/download.shtml";
const BASE: &str = "https://uscode.house.gov/download/";
const USER_AGENT: &str = "usc-kg/0.2 (research script)";

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().user_agent(USER_AGENT).try_proxy_from_env(true).build()
}

fn get(url: &str) -> Result<Vec<u8>> {
    let resp = agent().get(url).call().map_err(|e| anyhow!("{url}: {e}"))?;
    let mut buf = Vec::new();
    resp.into_reader().read_to_end(&mut buf)?;
    Ok(buf)
}

/// e.g. releasepoints/us/pl/119/36/xml_usc26@119-36.zip
pub fn find_title26_zip_url(html: &str) -> Result<(String, String)> {
    let re = Regex::new(r#"href="([^"]*xml_usc26@([0-9A-Za-z\-]+)\.zip)""#)?;
    let m = re.captures(html)?.ok_or_else(|| anyhow!("could not find the Title 26 XML link on {DOWNLOAD_PAGE}"))?;
    let href = &m[1];
    let url = if href.starts_with("http") { href.to_string() } else { format!("{BASE}{}", href.trim_start_matches('/')) };
    Ok((url, m[2].to_string()))
}

/// Extract only plain .xml members, refusing absolute or climbing paths and links.
pub fn safe_extract_xml(zip_path: &Path, dest: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(dest)?;
    let mut zf = zip::ZipArchive::new(fs::File::open(zip_path)?)?;
    let mut out = Vec::new();
    for i in 0..zf.len() {
        let mut f = zf.by_index(i)?;
        let name = f.name().to_string();
        if f.is_dir() || !name.to_lowercase().ends_with(".xml") {
            continue;
        }
        let p = Path::new(&name);
        let unsafe_path = p.is_absolute()
            || p.components().any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
            || name.starts_with('-')
            || f.is_symlink();
        if unsafe_path {
            eprintln!("skipping unsafe member {name:?}");
            continue;
        }
        let target = dest.join(p.file_name().ok_or_else(|| anyhow!("bad member {name:?}"))?);
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        fs::File::create(&target)?.write_all(&buf)?;
        out.push(target);
    }
    Ok(out)
}

pub fn run(out: &Path, zip: Option<&Path>, release_point: Option<&str>) -> Result<()> {
    fs::create_dir_all(out)?;
    let (zip_path, url, rp) = match zip {
        Some(z) => {
            let name = z.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
            let rp = match release_point {
                Some(r) => r.to_string(),
                None => Regex::new(r"@([0-9A-Za-z\-]+)\.zip$")?
                    .captures(&name)?
                    .map(|m| m[1].to_string())
                    .unwrap_or_else(|| "unknown".into()),
            };
            (z.to_path_buf(), format!("local file: {name}"), rp)
        }
        None => {
            let html = String::from_utf8_lossy(&get(DOWNLOAD_PAGE).context("fetching the OLRC download page")?).to_string();
            let (url, rp) = find_title26_zip_url(&html)?;
            let zip_path = out.join(format!("xml_usc26@{rp}.zip"));
            println!("downloading {url}");
            fs::write(&zip_path, get(&url)?)?;
            (zip_path, url, rp)
        }
    };
    let sha = format!("{:x}", Sha256::digest(fs::read(&zip_path)?));
    let xml_files = safe_extract_xml(&zip_path, &out.join("xml"))?;
    if xml_files.is_empty() {
        bail!("no XML found in the zip");
    }
    let source = json!({
        "source": "Office of the Law Revision Counsel, U.S. House of Representatives",
        "download_page": DOWNLOAD_PAGE,
        "url": url,
        "release_point": rp,
        "fetched_at_utc": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
        "zip_sha256": sha,
        "xml_files": xml_files.iter().map(|p| p.file_name().unwrap().to_string_lossy().to_string()).collect::<Vec<_>>(),
    });
    let text = serde_json::to_string_pretty(&source)?;
    fs::write(out.join("SOURCE.json"), text.clone() + "\n")?;
    println!("{text}");
    Ok(())
}
