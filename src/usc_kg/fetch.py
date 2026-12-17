"""Fetch Title 26 (Internal Revenue Code) of the US Code as USLM XML.

Source: Office of the Law Revision Counsel (OLRC), U.S. House of Representatives,
https://uscode.house.gov/download/download.shtml

The OLRC publishes each title as a zip of USLM XML at every "release point".
This script finds the current Title 26 XML zip on the download page, saves it
under data/raw/, unpacks the XML, and writes data/raw/SOURCE.json recording the
URL, release point, fetch time and SHA-256 so the build is reproducible.

If the download page can't be reached, pass --zip with a zip you downloaded
yourself from the page above (the "XML" link for Title 26).
"""
from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import re
import sys
import urllib.request
import zipfile
from pathlib import Path

DOWNLOAD_PAGE = "https://uscode.house.gov/download/download.shtml"
BASE = "https://uscode.house.gov/download/"
# e.g. releasepoints/us/pl/119/36/xml_usc26@119-36.zip
ZIP_RE = re.compile(r'href="([^"]*xml_usc26@([0-9A-Za-z\-]+)\.zip)"')
USER_AGENT = "usc-kg/0.1 (research script)"


def _get(url: str) -> bytes:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(req, timeout=120) as resp:
        return resp.read()


def find_title26_zip_url() -> tuple[str, str]:
    html = _get(DOWNLOAD_PAGE).decode("utf-8", errors="replace")
    m = ZIP_RE.search(html)
    if not m:
        raise SystemExit("Could not find the Title 26 XML link on " + DOWNLOAD_PAGE)
    href, release_point = m.group(1), m.group(2)
    url = href if href.startswith("http") else BASE + href.lstrip("/")
    return url, release_point


def safe_extract_xml(zip_path: Path, dest: Path) -> list[Path]:
    """Extract only plain .xml members, refusing absolute or climbing paths."""
    dest.mkdir(parents=True, exist_ok=True)
    out = []
    with zipfile.ZipFile(zip_path) as zf:
        for info in zf.infolist():
            name = info.filename
            if info.is_dir() or not name.lower().endswith(".xml"):
                continue
            p = Path(name)
            if p.is_absolute() or ".." in p.parts or name.startswith("-"):
                print(f"skipping unsafe member {name!r}", file=sys.stderr)
                continue
            target = dest / p.name
            with zf.open(info) as src, open(target, "wb") as fh:
                fh.write(src.read())
            out.append(target)
    return out


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--out", default="data/raw", help="output folder (default data/raw)")
    ap.add_argument("--zip", help="use a Title 26 XML zip you already downloaded")
    ap.add_argument("--release-point", help="release point label when using --zip, e.g. 119-36")
    args = ap.parse_args(argv)

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)

    if args.zip:
        zip_path = Path(args.zip)
        url = "local file: " + zip_path.name
        rp = args.release_point
        if not rp:
            m = re.search(r"@([0-9A-Za-z\-]+)\.zip$", zip_path.name)
            rp = m.group(1) if m else "unknown"
    else:
        url, rp = find_title26_zip_url()
        zip_path = out / f"xml_usc26@{rp}.zip"
        print(f"downloading {url}")
        zip_path.write_bytes(_get(url))

    sha = hashlib.sha256(zip_path.read_bytes()).hexdigest()
    xml_files = safe_extract_xml(zip_path, out / "xml")
    if not xml_files:
        raise SystemExit("no XML found in the zip")

    source = {
        "source": "Office of the Law Revision Counsel, U.S. House of Representatives",
        "download_page": DOWNLOAD_PAGE,
        "url": url,
        "release_point": rp,
        "fetched_at_utc": dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds"),
        "zip_sha256": sha,
        "xml_files": [p.name for p in xml_files],
    }
    (out / "SOURCE.json").write_text(json.dumps(source, indent=2) + "\n")
    print(json.dumps(source, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
