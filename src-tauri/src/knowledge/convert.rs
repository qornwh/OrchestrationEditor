//! 파일 가져오기: md·txt·pdf·docx를 Markdown 문서로 바꾼다 (기획서 8장 "변환").
//!
//! PDF는 쪽마다 `## p.N` 제목을 달아 쪽 번호 근거를 남기고, PDF·Word 원본은 `_source/`에 복사한다.
//! 외부에서 가져온 문서는 기본으로 reference(참고 자료) 방식이다.

use std::fs;
use std::io::Read;
use std::path::Path;

use super::{DocMeta, DocSummary, KbError, KbResult, Mode, SOURCE_DIR, Scope, Store, dates, parse, slug};

/// 한 번에 가져올 수 있는 파일 크기 상한
const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Markdown,
    Text,
    Pdf,
    Docx,
}

fn kind_of(path: &Path) -> Option<Kind> {
    match path.extension()?.to_string_lossy().to_ascii_lowercase().as_str() {
        "md" | "markdown" => Some(Kind::Markdown),
        "txt" => Some(Kind::Text),
        "pdf" => Some(Kind::Pdf),
        "docx" => Some(Kind::Docx),
        _ => None,
    }
}

pub const SUPPORTED: &[&str] = &["md", "markdown", "txt", "pdf", "docx"];

/// 파일 하나를 가져와 문서로 저장한다.
pub fn import(store: &Store, scope: Scope, file: &Path) -> KbResult<DocSummary> {
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let fail = |why: String| KbError::Import { file: name.clone(), why };

    let kind = kind_of(file).ok_or_else(|| fail(format!("지원하지 않는 형식입니다 (가능: {})", SUPPORTED.join(", "))))?;
    let size = fs::metadata(file).map_err(|e| fail(e.to_string()))?.len();
    if size > MAX_FILE_BYTES {
        return Err(fail("50MB보다 큰 파일은 가져올 수 없습니다".into()));
    }
    let stem = file.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "doc".into());

    let (mut meta, body) = match kind {
        Kind::Markdown => {
            let text = read_text(file).map_err(|e| fail(e))?;
            parse(&text).map_err(|e| fail(e.to_string()))?
        }
        Kind::Text => (DocMeta::default(), read_text(file).map_err(|e| fail(e))?),
        Kind::Pdf => (DocMeta::default(), pdf_to_markdown(file).map_err(|e| fail(e))?),
        Kind::Docx => (DocMeta::default(), docx_to_markdown(file).map_err(|e| fail(e))?),
    };
    if body.trim().is_empty() {
        return Err(fail("글자를 하나도 읽지 못했습니다. 스캔한 이미지 PDF라면 글자 인식(OCR)이 필요합니다".into()));
    }

    if meta.title.trim().is_empty() {
        meta.title = stem.clone();
    }
    if meta.source.is_empty() {
        meta.source = name.clone();
    }
    if meta.as_of.is_empty() {
        // 파일을 마지막으로 고친 날을 기준일로 본다
        meta.as_of = fs::metadata(file)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| dates::format((d.as_secs() / 86_400) as i64))
            .unwrap_or_else(|| dates::format(dates::today()));
    }
    if kind != Kind::Markdown {
        meta.mode = Mode::Reference;
    }

    let id = store.unique_id(scope, &slug(&meta.title));
    let doc = store.save(scope, Some(&id), meta, &body)?;

    if matches!(kind, Kind::Pdf | Kind::Docx) {
        let src_dir = store.dir(scope).join(SOURCE_DIR);
        fs::create_dir_all(&src_dir)?;
        let ext = file.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        fs::copy(file, src_dir.join(format!("{}.{ext}", doc.id)))?;
    }

    store
        .list()
        .into_iter()
        .find(|d| d.scope == scope && d.id == doc.id)
        .ok_or_else(|| KbError::NotFound(doc.id))
}

/// UTF-8로 읽고, 실패하면 BOM을 보고 UTF-16으로 읽는다 (메모장 저장 파일 대비).
fn read_text(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8(rest.to_vec()).map_err(|e| e.to_string());
    }
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
            .collect();
        return String::from_utf16(&units).map_err(|e| e.to_string());
    }
    String::from_utf8(bytes).map_err(|_| "UTF-8 텍스트가 아닙니다. UTF-8로 저장한 뒤 다시 가져오세요".into())
}

fn pdf_to_markdown(path: &Path) -> Result<String, String> {
    let pages = pdf_extract::extract_text_by_pages(path).map_err(|e| format!("PDF를 읽지 못했습니다: {e}"))?;
    Ok(pages_to_markdown(&pages))
}

/// 쪽마다 제목을 달고, 줄 끝 공백과 연속 빈 줄을 정리한다.
pub fn pages_to_markdown(pages: &[String]) -> String {
    let mut out = String::new();
    for (i, page) in pages.iter().enumerate() {
        let text = tidy(page);
        if text.is_empty() {
            continue;
        }
        out.push_str(&format!("## p.{}\n\n{}\n\n", i + 1, text));
    }
    out.trim_end().to_string()
}

fn tidy(text: &str) -> String {
    let mut out = String::new();
    let mut blank = 0;
    for line in text.lines().map(str::trim_end) {
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_string()
}

fn docx_to_markdown(path: &Path) -> Result<String, String> {
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| "Word(docx) 파일이 아니거나 손상됐습니다".to_string())?;
    let mut xml = String::new();
    zip.by_name("word/document.xml")
        .map_err(|_| "Word 본문(word/document.xml)을 찾지 못했습니다".to_string())?
        .read_to_string(&mut xml)
        .map_err(|e| e.to_string())?;
    Ok(docx_xml_to_text(&xml))
}

/// document.xml에서 글자만 뽑는다: 문단(w:p)은 줄바꿈, 탭(w:tab)은 탭, 줄바꿈(w:br)은 줄바꿈.
/// 제목 스타일(Heading1~3, 제목1~3)은 Markdown 제목으로 바꾼다.
pub fn docx_xml_to_text(xml: &str) -> String {
    let mut out = String::new();
    let mut para = String::new();
    let mut heading: Option<usize> = None;
    let mut in_text = false;
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        if in_text {
            para.push_str(&unescape(&rest[..lt]));
        }
        let Some(gt) = rest[lt..].find('>') else { break };
        let tag = &rest[lt + 1..lt + gt];
        rest = &rest[lt + gt + 1..];
        let name = tag.trim_start_matches('/').split([' ', '/']).next().unwrap_or("");
        let closing = tag.starts_with('/');
        let self_closing = tag.ends_with('/');
        match name {
            "w:t" if !closing && !self_closing => in_text = true,
            "w:t" if closing => in_text = false,
            "w:tab" => para.push('\t'),
            "w:br" | "w:cr" => para.push('\n'),
            "w:pStyle" => heading = heading_level(tag),
            "w:p" if closing => {
                let line = para.trim_end();
                match heading {
                    Some(level) if !line.trim().is_empty() => {
                        out.push_str(&"#".repeat(level));
                        out.push(' ');
                        out.push_str(line.trim());
                        out.push_str("\n\n");
                    }
                    _ => {
                        out.push_str(line);
                        out.push('\n');
                    }
                }
                para.clear();
                heading = None;
            }
            _ => {}
        }
    }
    tidy(&out)
}

fn heading_level(tag: &str) -> Option<usize> {
    let val = tag.split("w:val=\"").nth(1)?.split('"').next()?.to_ascii_lowercase();
    let digit = val.chars().last()?.to_digit(10)? as usize;
    let is_heading = val.starts_with("heading") || val.starts_with("제목") || val.starts_with("title");
    (is_heading && (1..=3).contains(&digit)).then_some(digit + 1) // 문서 제목은 머리말에 있으니 ##부터
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn store() -> (tempfile::TempDir, Store) {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(&d.path().join("proj"), &d.path().join("app"));
        (d, s)
    }

    #[test]
    fn docx_text_paragraphs_headings_and_escapes() {
        let xml = r#"<w:document><w:body>
<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>개요</w:t></w:r></w:p>
<w:p><w:r><w:t xml:space="preserve">A &amp; B </w:t></w:r><w:r><w:tab/><w:t>&lt;끝&gt;</w:t></w:r></w:p>
<w:p></w:p>
<w:p><w:r><w:t>둘째</w:t><w:br/><w:t>줄</w:t></w:r></w:p>
</w:body></w:document>"#;
        assert_eq!(docx_xml_to_text(xml), "## 개요\n\nA & B \t<끝>\n\n둘째\n줄");
    }

    #[test]
    fn pages_get_page_headings() {
        let md = pages_to_markdown(&["첫 쪽  \n\n\n\n내용".into(), "   ".into(), "셋째".into()]);
        assert_eq!(md, "## p.1\n\n첫 쪽\n\n내용\n\n## p.3\n\n셋째");
    }

    #[test]
    fn import_markdown_keeps_frontmatter() {
        let (d, s) = store();
        let f = d.path().join("rules.md");
        fs::write(&f, "---\ntitle: 규칙\nmode: always\n---\n본문").unwrap();
        let doc = import(&s, Scope::Team, &f).unwrap();
        assert_eq!(doc.id, "규칙");
        assert_eq!(doc.meta.mode, Mode::Always);
        assert_eq!(doc.meta.source, "rules.md");
        assert!(!doc.meta.as_of.is_empty());
    }

    #[test]
    fn import_text_utf16_and_reference_mode() {
        let (d, s) = store();
        let f = d.path().join("메모.txt");
        let mut bytes = vec![0xFF, 0xFE];
        for u in "안녕 notes".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(&f, bytes).unwrap();
        let doc = import(&s, Scope::Personal, &f).unwrap();
        assert_eq!(doc.meta.title, "메모");
        assert_eq!(doc.meta.mode, Mode::Reference);
        assert_eq!(s.get(Scope::Personal, &doc.id).unwrap().body, "안녕 notes\n");
    }

    #[test]
    fn import_docx_copies_source() {
        let (d, s) = store();
        let f = d.path().join("guide.docx");
        {
            let mut w = zip::ZipWriter::new(fs::File::create(&f).unwrap());
            w.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(br#"<w:document><w:body><w:p><w:r><w:t>Hello docx</w:t></w:r></w:p></w:body></w:document>"#).unwrap();
            w.finish().unwrap();
        }
        let doc = import(&s, Scope::Team, &f).unwrap();
        assert!(doc.has_source);
        assert_eq!(s.get(Scope::Team, &doc.id).unwrap().body, "Hello docx\n");
        assert!(s.team.join("_source").join("guide.docx").exists());
        s.delete(Scope::Team, &doc.id).unwrap();
        assert!(!s.team.join("_source").join("guide.docx").exists(), "문서를 지우면 원본도 지움");
    }

    #[test]
    fn rejects_unsupported_and_empty() {
        let (d, s) = store();
        let f = d.path().join("a.exe");
        fs::write(&f, "x").unwrap();
        assert!(import(&s, Scope::Team, &f).unwrap_err().to_string().contains("지원하지 않는"));
        let f = d.path().join("empty.txt");
        fs::write(&f, "   ").unwrap();
        assert!(import(&s, Scope::Team, &f).is_err());
    }
}
