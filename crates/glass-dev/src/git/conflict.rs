//! Text conflict regions shared by Git recovery and the TUI.

use std::ops::Range;

pub(crate) struct ConflictRegion {
    pub range: Range<usize>,
    pub ours: Range<usize>,
    pub theirs: Range<usize>,
    pub line: usize,
}

pub(crate) fn has_conflict_markers(content: &str) -> bool {
    content.lines().any(|line| {
        ['<', '>']
            .into_iter()
            .any(|kind| marker_size(line, kind).is_some())
    })
}

fn marker_size(line: &str, kind: char) -> Option<usize> {
    let line = line.trim_end_matches(['\r', '\n']);
    let count = line
        .chars()
        .take_while(|character| *character == kind)
        .count();
    let tail = &line[count..];
    (count >= 7 && (tail.is_empty() || (kind != '=' && tail.starts_with(' ')))).then_some(count)
}

pub(crate) fn conflict_regions(content: &str) -> Result<Vec<ConflictRegion>, String> {
    let mut regions = Vec::new();
    let mut lines = content.split_inclusive('\n').enumerate();
    let mut offset = 0;
    while let Some((line_number, line)) = lines.next() {
        let start = offset;
        offset += line.len();
        let Some(size) = marker_size(line, '<') else {
            continue;
        };
        let ours_start = offset;
        let mut ours_end = None;
        let mut theirs_start = None;
        let mut completed = false;
        for (_, line) in lines.by_ref() {
            let line_start = offset;
            offset += line.len();
            if marker_size(line, '<').is_some() {
                return Err("Nested conflict markers need manual editing".into());
            }
            if marker_size(line, '|') == Some(size) && ours_end.is_none() && theirs_start.is_none()
            {
                ours_end = Some(line_start);
            } else if marker_size(line, '=') == Some(size) && theirs_start.is_none() {
                ours_end.get_or_insert(line_start);
                theirs_start = Some(offset);
            } else if marker_size(line, '>') == Some(size)
                && let Some(theirs_start) = theirs_start
            {
                regions.push(ConflictRegion {
                    range: start..offset,
                    ours: ours_start..ours_end.expect("separator set ours end"),
                    theirs: theirs_start..line_start,
                    line: line_number + 1,
                });
                completed = true;
                break;
            }
        }
        if !completed {
            return Err("Conflict markers are incomplete. Edit the merged result manually.".into());
        }
    }
    Ok(regions)
}

pub(crate) fn choose_region(content: &str, index: usize, side: char) -> Result<String, String> {
    let regions = conflict_regions(content)?;
    let region = regions
        .get(index)
        .ok_or("Select an unresolved conflict region")?;
    let replacement = match side {
        '2' => content[region.ours.clone()].to_owned(),
        '3' => content[region.theirs.clone()].to_owned(),
        'b' => format!(
            "{}{}",
            &content[region.ours.clone()],
            &content[region.theirs.clone()]
        ),
        _ => return Err("Unknown conflict choice".into()),
    };
    let mut proposed = content.to_owned();
    proposed.replace_range(region.range.clone(), &replacement);
    Ok(proposed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_preserve_unconflicted_text_and_handle_diff3_crlf_regions() {
        let source = "before\r\n<<<<<<< ours\r\nleft\r\n||||||| base\r\nancestor\r\n=======\r\nright\r\n>>>>>>> theirs\r\nafter\r\n";
        let regions = conflict_regions(source).unwrap();
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].line, 2);
        assert_eq!(
            choose_region(source, 0, '2').unwrap(),
            "before\r\nleft\r\nafter\r\n"
        );
        assert_eq!(
            choose_region(source, 0, '3').unwrap(),
            "before\r\nright\r\nafter\r\n"
        );
        assert_eq!(
            choose_region(source, 0, 'b').unwrap(),
            "before\r\nleft\r\nright\r\nafter\r\n"
        );
        assert!(!has_conflict_markers(
            &choose_region(source, 0, 'b').unwrap()
        ));
        assert!(conflict_regions("<<<<<<< ours\nunfinished\n").is_err());
        assert!(conflict_regions("heading\n=======\n").unwrap().is_empty());
    }

    #[test]
    fn choosing_a_later_region_preserves_unicode_and_custom_marker_sizes() {
        let first =
            "α\n<<<<<<<<<< ours\nfirst ours\n==========\nfirst theirs\n>>>>>>>>>> theirs\ncommon\n";
        let source =
            format!("{first}<<<<<<< ours\nsecond ours\n=======\nsecond theirs\n>>>>>>> theirs");
        let regions = conflict_regions(&source).unwrap();
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[1].line, 8);
        assert_eq!(
            choose_region(&source, 1, '3').unwrap(),
            format!("{first}second theirs\n")
        );
        assert!(
            conflict_regions("<<<<<<< ours\n<<<<<<< nested\n=======\nend\n>>>>>>> theirs\n")
                .is_err()
        );
    }
}
