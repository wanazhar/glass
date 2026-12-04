//! Bounded LCOV/Cobertura import with project-confined, source-pinned annotations.
use std::{collections::BTreeMap, path::Path};
#[derive(Clone)]
pub(crate) struct File {
    pub source: String,
    pub lines: BTreeMap<u32, u64>,
}
impl File {
    pub fn summary(&self) -> String {
        let hit = self.lines.values().filter(|n| **n > 0).count();
        format!(
            "{hit}/{} lines ({:.1}%)",
            self.lines.len(),
            100.0 * hit as f64 / self.lines.len().max(1) as f64
        )
    }
}
pub(crate) struct Report {
    pub files: BTreeMap<String, File>,
    pub path: String,
}
fn number(text: &str) -> Result<u32, String> {
    text.parse::<u32>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| "Invalid coverage line number".into())
}
fn parse_lcov(text: &str) -> Result<BTreeMap<String, BTreeMap<u32, u64>>, String> {
    let mut files: BTreeMap<String, BTreeMap<u32, u64>> = BTreeMap::new();
    let mut path = None;
    let mut records = 0usize;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("SF:") {
            if value.is_empty() || value.len() > 4096 {
                return Err("Invalid LCOV source path".into());
            }
            path = Some(value.to_owned());
        } else if let Some(value) = line.strip_prefix("DA:") {
            let mut fields = value.split(',');
            let n = number(fields.next().unwrap_or(""))?;
            let hits = fields
                .next()
                .ok_or("LCOV hit count missing")?
                .parse::<u64>()
                .map_err(|e| e.to_string())?;
            let file = files
                .entry(path.as_ref().ok_or("LCOV DA requires SF")?.clone())
                .or_default();
            if !file.contains_key(&n) {
                records += 1;
            }
            let count = file.entry(n).or_default();
            *count = count.saturating_add(hits);
        } else if line == "end_of_record" {
            path = None;
        }
        if files.len() > 1024 || records > 1_000_000 {
            return Err("Coverage index exceeds file/line limits".into());
        }
    }
    Ok(files)
}
fn attribute(
    event: &quick_xml::events::BytesStart<'_>,
    name: &[u8],
) -> Result<Option<String>, String> {
    for attr in event.attributes() {
        let attr = attr.map_err(|e| e.to_string())?;
        if attr.key.as_ref() == name {
            return attr
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map(|s| Some(s.into_owned()))
                .map_err(|e| e.to_string());
        }
    }
    Ok(None)
}
type SourceLines = BTreeMap<String, BTreeMap<u32, u64>>;
fn parse_xml(text: &str) -> Result<(SourceLines, Vec<String>), String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(text);
    reader.config_mut().trim_text(true);
    let mut files: BTreeMap<String, BTreeMap<u32, u64>> = BTreeMap::new();
    let mut path = None;
    let mut sources = Vec::new();
    let mut in_source = false;
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(ref e) | Event::Empty(ref e) => match e.name().as_ref() {
                b"source" => in_source = true,
                b"class" => {
                    path = attribute(e, b"filename")?;
                    if path.as_ref().is_some_and(|p| p.len() > 4096) {
                        return Err("Coverage source path too long".into());
                    }
                }
                b"line" => {
                    if let Some(path) = &path {
                        let n = number(
                            &attribute(e, b"number")?.ok_or("Coverage line number missing")?,
                        )?;
                        let hits = attribute(e, b"hits")?
                            .ok_or("Coverage hits missing")?
                            .parse::<u64>()
                            .map_err(|e| e.to_string())?;
                        // Cobertura may repeat a line under both class and method.
                        let count = files.entry(path.clone()).or_default().entry(n).or_default();
                        *count = (*count).max(hits);
                    }
                }
                _ => {}
            },
            Event::Text(e) if in_source => {
                sources.push(
                    quick_xml::escape::unescape(&e.decode().map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())?
                        .into_owned(),
                );
                if sources.len() > 16 {
                    return Err("Too many coverage source roots".into());
                }
            }
            Event::End(e) if e.name().as_ref() == b"source" => in_source = false,
            Event::End(e) if e.name().as_ref() == b"class" => path = None,
            Event::DocType(_) => return Err("Coverage XML cannot contain a DTD".into()),
            Event::Eof => break,
            _ => {}
        }
        if files.len() > 1024 {
            return Err("Coverage exceeds 1024 files".into());
        }
    }
    Ok((files, sources))
}
pub(crate) fn import(root: &Path, path: &str) -> Result<Report, String> {
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let report = root.join(path).canonicalize().map_err(|e| e.to_string())?;
    if !report.starts_with(&root) || !report.is_file() {
        return Err("Coverage report must be a project file".into());
    }
    let bytes =
        crate::testing::read_bounded_file(&report, 8 * 1024 * 1024).map_err(|e| e.to_string())?;
    let text = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
    let (raw, sources) = if text.trim_start().starts_with('<') {
        parse_xml(text)?
    } else {
        (parse_lcov(text)?, Vec::new())
    };
    if raw.is_empty() {
        return Err("No line coverage records found".into());
    }
    let mut files = BTreeMap::new();
    let mut total = 0;
    for (path, lines) in raw {
        let source = std::iter::once(root.join(&path))
            .chain(sources.iter().map(|s| root.join(s).join(&path)))
            .filter_map(|p| p.canonicalize().ok())
            .find(|p| p.starts_with(&root) && p.is_file())
            .ok_or_else(|| format!("Coverage source unavailable inside project: {path}"))?;
        let bytes = crate::testing::read_bounded_file(&source, 2 * 1024 * 1024)
            .map_err(|e| e.to_string())?;
        total += bytes.len();
        if total > 16 * 1024 * 1024 {
            return Err("Coverage sources exceed 16 MiB".into());
        }
        let source_text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
        let line_count = source_text.split('\n').count();
        if lines.len() > 100_000 || lines.keys().any(|n| *n as usize > line_count) {
            return Err("Coverage lines exceed source bounds".into());
        }
        let relative = source
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let file = files.entry(relative).or_insert_with(|| File {
            source: source_text,
            lines: BTreeMap::new(),
        });
        for (line, hits) in lines {
            let count = file.lines.entry(line).or_default();
            *count = (*count).max(hits);
        }
    }
    Ok(Report {
        files,
        path: path.into(),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coverage_merges_records_preserves_uncovered_lines_and_confines_sources() {
        let root = std::env::temp_dir().join(crate::thread_store::random_id("coverage").unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.rs"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(
            root.join("lcov.info"),
            "SF:a.rs\nDA:1,2\nDA:2,0\nend_of_record\nSF:a.rs\nDA:1,3\nend_of_record\n",
        )
        .unwrap();
        let report = import(&root, "lcov.info").unwrap();
        assert_eq!(report.files["a.rs"].lines[&1], 5);
        assert_eq!(report.files["a.rs"].lines[&2], 0);
        assert!(report.files["a.rs"].summary().contains("50.0%"));
        std::fs::write(root.join("coverage.xml"),"<coverage><packages><package><classes><class filename='a.rs'><lines><line number='1' hits='1'/><line number='3' hits='0'/></lines></class></classes></package></packages></coverage>").unwrap();
        assert_eq!(
            import(&root, "coverage.xml").unwrap().files["a.rs"].lines[&3],
            0
        );
        std::fs::write(
            root.join("lcov.info"),
            "SF:../outside.rs\nDA:1,1\nend_of_record\n",
        )
        .unwrap();
        assert!(import(&root, "lcov.info").is_err());
        assert!(parse_xml("<!DOCTYPE coverage><coverage/>").is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
