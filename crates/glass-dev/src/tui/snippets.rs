//! Bounded TextMate-style snippet parsing, linked fields and transformations.
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};
#[derive(Clone, Debug)]
enum Part {
    Text(String),
    Field(u32, Option<Vec<Part>>),
    Variable(String, Vec<Part>),
    Transform(Key, String, String, String),
}
#[derive(Clone, Debug)]
enum Key {
    Field(u32),
    Variable(String),
}
#[derive(Clone, Debug)]
pub(super) struct Model {
    parts: Vec<Part>,
    definitions: BTreeMap<u32, Vec<Part>>,
    values: BTreeMap<u32, String>,
    variables: BTreeMap<String, String>,
}
pub(super) struct Expansion {
    pub text: String,
    pub ids: Vec<u32>,
    pub ranges: Vec<Range<usize>>,
}
struct Parser<'a> {
    text: &'a str,
    at: usize,
    nodes: usize,
}
impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }
    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        Some(c)
    }
    fn escaped(&mut self) -> Result<char, String> {
        self.next().ok_or("Incomplete snippet escape".into())
    }
    fn take_until(&mut self, end: char) -> Result<String, String> {
        let mut out = String::new();
        while let Some(c) = self.next() {
            if c == end {
                return Ok(out);
            }
            if c == '\\' {
                let c = self.escaped()?;
                if c != end {
                    out.push('\\');
                }
                out.push(c);
            } else {
                out.push(c);
            }
        }
        Err("Unclosed snippet expression".into())
    }
    fn format(&mut self) -> Result<String, String> {
        let mut out = String::new();
        let mut braces = 0;
        while let Some(c) = self.next() {
            if c == '/' && braces == 0 {
                return Ok(out);
            }
            if c == '\\' {
                out.push(c);
                out.push(self.escaped()?);
                continue;
            }
            if c == '{' {
                braces += 1;
            }
            if c == '}' {
                if braces == 0 {
                    return Err("Invalid snippet transform format".into());
                }
                braces -= 1;
            }
            if braces > 16 {
                return Err("Snippet format nesting exceeds 16".into());
            }
            out.push(c);
        }
        Err("Unclosed snippet transform".into())
    }
    fn parts(&mut self, end: bool, depth: usize) -> Result<Vec<Part>, String> {
        if depth > 16 {
            return Err("Snippet nesting exceeds 16".into());
        }
        let mut parts = Vec::new();
        let mut text = String::new();
        while let Some(c) = self.next() {
            if c == '}' && end {
                if !text.is_empty() {
                    parts.push(Part::Text(text));
                }
                return Ok(parts);
            }
            if c == '\\' {
                text.push(self.escaped()?);
                continue;
            }
            if c != '$' {
                text.push(c);
                continue;
            }
            if !text.is_empty() {
                parts.push(Part::Text(std::mem::take(&mut text)));
            }
            self.nodes += 1;
            if self.nodes > 512 {
                return Err("Snippet contains too many expressions".into());
            }
            let braced = self.peek() == Some('{');
            if braced {
                self.next();
            }
            let mut name = String::new();
            let numeric = self.peek().is_some_and(|c| c.is_ascii_digit());
            while self.peek().is_some_and(|c| {
                if numeric {
                    c.is_ascii_digit()
                } else {
                    c.is_ascii_alphanumeric() || c == '_'
                }
            }) {
                name.push(self.next().unwrap());
            }
            if name.is_empty() {
                return Err(
                    "Snippet dollar must name a field or variable; escape a literal dollar".into(),
                );
            }
            let key = if name.bytes().all(|c| c.is_ascii_digit()) {
                Key::Field(
                    name.parse()
                        .map_err(|_| "Snippet field number is too large")?,
                )
            } else {
                Key::Variable(name.clone())
            };
            let mut default = None;
            if braced {
                match self.next() {
                    Some('}') => {}
                    Some(':') => default = Some(self.parts(true, depth + 1)?),
                    Some('|') => {
                        if !matches!(key, Key::Field(_)) {
                            return Err("Choices require a numbered snippet field".into());
                        }
                        let mut first = String::new();
                        let mut current = String::new();
                        let mut picked = false;
                        loop {
                            match self.next() {
                                Some('\\') => current.push(self.escaped()?),
                                Some(',') => {
                                    if !picked {
                                        first = std::mem::take(&mut current);
                                        picked = true;
                                    }
                                }
                                Some('|') if self.next() == Some('}') => {
                                    if !picked {
                                        first = current;
                                    }
                                    break;
                                }
                                Some(c) => current.push(c),
                                None => return Err("Unclosed snippet choice".into()),
                            }
                        }
                        default = Some(vec![Part::Text(first)]);
                    }
                    Some('/') => {
                        let pattern = self.take_until('/')?;
                        let format = self.format()?;
                        let flags = self.take_until('}')?;
                        parts.push(Part::Transform(key, pattern, format, flags));
                        continue;
                    }
                    _ => return Err("Invalid snippet placeholder".into()),
                }
            }
            parts.push(match key {
                Key::Field(n) => Part::Field(n, default),
                Key::Variable(name) => Part::Variable(name, default.unwrap_or_default()),
            });
        }
        if end {
            return Err("Unclosed snippet placeholder".into());
        }
        if !text.is_empty() {
            parts.push(Part::Text(text));
        }
        Ok(parts)
    }
}
impl Model {
    pub fn parse(template: &str, variables: BTreeMap<String, String>) -> Result<Self, String> {
        if template.len() > 64 * 1024 {
            return Err("Snippet exceeds 64 KiB".into());
        }
        let parts = Parser {
            text: template,
            at: 0,
            nodes: 0,
        }
        .parts(false, 0)?;
        let mut definitions = BTreeMap::new();
        fn gather(parts: &[Part], definitions: &mut BTreeMap<u32, Vec<Part>>) {
            for part in parts {
                match part {
                    Part::Field(id, Some(children)) => {
                        definitions.entry(*id).or_insert_with(|| children.clone());
                        gather(children, definitions);
                    }
                    Part::Variable(_, children) => gather(children, definitions),
                    _ => {}
                }
            }
        }
        gather(&parts, &mut definitions);
        let model = Self {
            parts,
            definitions,
            values: BTreeMap::new(),
            variables,
        };
        model.expand()?;
        Ok(model)
    }
    fn value(&self, key: &Key, stack: &mut BTreeSet<u32>) -> Result<String, String> {
        match key {
            Key::Variable(name) => Ok(self.variables.get(name).cloned().unwrap_or_default()),
            Key::Field(id) => {
                if let Some(value) = self.values.get(id) {
                    return Ok(value.clone());
                }
                if !stack.insert(*id) {
                    return Err("Snippet placeholder refers recursively to itself".into());
                }
                let value = if let Some(parts) = self.definitions.get(id) {
                    self.plain(parts, stack)?
                } else {
                    String::new()
                };
                stack.remove(id);
                Ok(value)
            }
        }
    }
    fn plain(&self, parts: &[Part], stack: &mut BTreeSet<u32>) -> Result<String, String> {
        let mut text = String::new();
        for part in parts {
            let value = match part {
                Part::Text(s) => s.clone(),
                Part::Field(id, _) => self.value(&Key::Field(*id), stack)?,
                Part::Variable(name, fallback) => match self.variables.get(name) {
                    Some(value) => value.clone(),
                    None => self.plain(fallback, stack)?,
                },
                Part::Transform(key, regex, format, flags) => {
                    transform(&self.value(key, stack)?, regex, format, flags)?
                }
            };
            text.push_str(&value);
            if text.len() > 1024 * 1024 {
                return Err("Expanded snippet exceeds 1 MiB".into());
            }
        }
        Ok(text)
    }
    pub fn set(&mut self, id: u32, text: String) -> Result<(), String> {
        if text.len() > 1024 * 1024 {
            return Err("Snippet field exceeds 1 MiB".into());
        }
        self.values.insert(id, text);
        Ok(())
    }
    pub fn expand(&self) -> Result<Expansion, String> {
        fn render(
            model: &Model,
            parts: &[Part],
            text: &mut String,
            positions: &mut BTreeMap<u32, Range<usize>>,
            expanded: &mut BTreeSet<u32>,
        ) -> Result<(), String> {
            for part in parts {
                match part {
                    Part::Text(s) => text.push_str(s),
                    Part::Field(id, _) => {
                        let start = text.len();
                        if !model.values.contains_key(id)
                            && expanded.insert(*id)
                            && let Some(children) = model.definitions.get(id)
                        {
                            render(model, children, text, positions, expanded)?;
                        } else {
                            text.push_str(&model.value(&Key::Field(*id), &mut BTreeSet::new())?);
                        }
                        positions.entry(*id).or_insert(start..text.len());
                    }
                    Part::Variable(name, fallback) => {
                        if let Some(value) = model.variables.get(name) {
                            text.push_str(value);
                        } else {
                            render(model, fallback, text, positions, expanded)?;
                        }
                    }
                    Part::Transform(key, regex, format, flags) => text.push_str(&transform(
                        &model.value(key, &mut BTreeSet::new())?,
                        regex,
                        format,
                        flags,
                    )?),
                }
                if text.len() > 1024 * 1024 {
                    return Err("Expanded snippet exceeds 1 MiB".into());
                }
            }
            Ok(())
        }
        let mut text = String::new();
        let mut positions = BTreeMap::new();
        render(
            self,
            &self.parts,
            &mut text,
            &mut positions,
            &mut BTreeSet::new(),
        )?;
        let final_stop = positions.remove(&0);
        let mut ids = Vec::new();
        let mut ranges = Vec::new();
        for (id, range) in positions {
            ids.push(id);
            ranges.push(range);
        }
        if let Some(range) = final_stop {
            ids.push(0);
            ranges.push(range);
        }
        Ok(Expansion { text, ids, ranges })
    }
}
fn case(value: &str, method: &str) -> Result<String, String> {
    let words = || {
        value
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    };
    let capitalize = |s: &str| {
        let mut chars = s.chars();
        chars
            .next()
            .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
            .unwrap_or_default()
    };
    Ok(match method {
        "upcase" => value.to_uppercase(),
        "downcase" => value.to_lowercase(),
        "capitalize" => capitalize(value),
        "pascalcase" => words().iter().map(|s| capitalize(s)).collect::<String>(),
        "camelcase" => words()
            .iter()
            .enumerate()
            .map(|(i, s)| {
                if i == 0 {
                    s.to_lowercase()
                } else {
                    capitalize(s)
                }
            })
            .collect(),
        _ => return Err(format!("Unsupported snippet case modifier {method}")),
    })
}
fn replacement(format: &str, captures: &regex::Captures<'_>) -> Result<String, String> {
    let mut p = Parser {
        text: format,
        at: 0,
        nodes: 0,
    };
    let mut out = String::new();
    while let Some(c) = p.next() {
        if c == '\\' {
            out.push(p.escaped()?);
            continue;
        }
        if c != '$' {
            out.push(c);
            continue;
        }
        let braced = p.peek() == Some('{');
        if braced {
            p.next();
        }
        let mut number = String::new();
        while p.peek().is_some_and(|c| c.is_ascii_digit()) {
            number.push(p.next().unwrap());
        }
        let n: usize = number
            .parse()
            .map_err(|_| "Snippet replacement needs a capture number")?;
        let value = captures.get(n).map_or("", |m| m.as_str());
        if !braced {
            out.push_str(value);
            continue;
        }
        let spec = p.take_until('}')?;
        if spec.is_empty() {
            out.push_str(value);
        } else if let Some(method) = spec.strip_prefix(":/") {
            out.push_str(&case(value, method)?);
        } else if let Some(yes) = spec.strip_prefix(":+") {
            if !value.is_empty() {
                out.push_str(yes);
            }
        } else if let Some(no) = spec.strip_prefix(":-") {
            out.push_str(if value.is_empty() { no } else { value });
        } else if let Some(branch) = spec.strip_prefix(":?") {
            let (yes, no) = branch
                .split_once(':')
                .ok_or("Snippet conditional format needs both branches")?;
            out.push_str(if value.is_empty() { no } else { yes });
        } else if let Some(default) = spec.strip_prefix(':') {
            out.push_str(if value.is_empty() { default } else { value });
        } else {
            return Err("Invalid snippet capture format".into());
        }
    }
    Ok(out)
}
fn transform(input: &str, pattern: &str, format: &str, flags: &str) -> Result<String, String> {
    if flags
        .chars()
        .any(|c| !matches!(c, 'g' | 'i' | 'm' | 's' | 'u'))
    {
        return Err("Snippet transform supports g/i/m/s/u flags".into());
    }
    let regex = regex::RegexBuilder::new(pattern)
        .case_insensitive(flags.contains('i'))
        .multi_line(flags.contains('m'))
        .dot_matches_new_line(flags.contains('s'))
        .size_limit(1024 * 1024)
        .build()
        .map_err(|e| format!("Unsupported snippet regular expression: {e}"))?;
    let mut result = String::new();
    let mut last = 0;
    for captures in regex.captures_iter(input) {
        let m = captures.get(0).unwrap();
        result.push_str(&input[last..m.start()]);
        result.push_str(&replacement(format, &captures)?);
        last = m.end();
        if result.len() > 1024 * 1024 {
            return Err("Snippet transform exceeds 1 MiB".into());
        }
        if !flags.contains('g') {
            break;
        }
    }
    result.push_str(&input[last..]);
    Ok(result)
}
pub(super) fn variables(capture: &super::code_assist::Capture) -> BTreeMap<String, String> {
    let path = std::path::Path::new(&capture.path);
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let line = capture
        .content
        .lines()
        .nth(capture.position.line.saturating_sub(1) as usize)
        .unwrap_or_default();
    BTreeMap::from([
        ("TM_FILENAME".into(), filename.into()),
        (
            "TM_FILENAME_BASE".into(),
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .into(),
        ),
        ("RELATIVE_FILEPATH".into(), capture.path.clone()),
        (
            "TM_DIRECTORY".into(),
            path.parent()
                .map_or(String::new(), |p| p.to_string_lossy().into()),
        ),
        (
            "TM_LINE_INDEX".into(),
            capture.position.line.saturating_sub(1).to_string(),
        ),
        ("TM_LINE_NUMBER".into(), capture.position.line.to_string()),
        ("TM_CURRENT_LINE".into(), line.into()),
    ])
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linked_nested_fields_and_transforms_follow_edited_values() {
        let mut model = Model::parse(
            "${1:hello ${2:world}} / $1 / ${2/(.*)/${1:/upcase}/} / $0",
            BTreeMap::new(),
        )
        .unwrap();
        let initial = model.expand().unwrap();
        assert_eq!(initial.text, "hello world / hello world / WORLD / ");
        assert_eq!(initial.ids, vec![1, 2, 0]);
        model.set(2, "planet".into()).unwrap();
        assert_eq!(
            model.expand().unwrap().text,
            "hello planet / hello planet / PLANET / "
        );
        model.set(1, "replacement".into()).unwrap();
        assert_eq!(model.expand().unwrap().ids, vec![1, 0]);
    }
    #[test]
    fn snippets_resolve_choices_variables_and_global_conditional_transforms() {
        let vars = BTreeMap::from([("TM_FILENAME".into(), "hello-world.rs".into())]);
        let model=Model::parse("${1|red,blue|} $1 ${TM_FILENAME/(.*)\\..+$/${1:/pascalcase}/} ${UNKNOWN:fallback} ${1/(r)(ed)/${1:+yes}${2:?ok:no}/g}",vars).unwrap();
        assert_eq!(
            model.expand().unwrap().text,
            "red red HelloWorld fallback yesok"
        );
        assert!(Model::parse("${1:${1}}", BTreeMap::new()).is_err());
        assert!(Model::parse("${1/a/b/x}", BTreeMap::new()).is_err());
    }
}
