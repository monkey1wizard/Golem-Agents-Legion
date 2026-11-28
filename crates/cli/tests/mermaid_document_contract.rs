fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&level) || line.as_bytes().get(level) != Some(&b' ') {
        return None;
    }
    Some((level, line[level + 1..].trim()))
}

fn unique_line_index(lines: &[&str], predicate: impl Fn(&str) -> bool, label: &str) -> usize {
    let matches = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| predicate(line).then_some(index))
        .collect::<Vec<_>>();
    assert_eq!(matches.len(), 1, "expected exactly one {label}");
    matches[0]
}

fn enclosing_heading_level(lines: &[&str], line_index: usize) -> usize {
    lines[..line_index]
        .iter()
        .rev()
        .find_map(|line| heading(line).map(|(level, _)| level))
        .expect("planning-check row must be under an ATX heading")
}

fn section_body<'a>(lines: &'a [&'a str], heading_index: usize) -> String {
    let (level, _) = heading(lines[heading_index]).expect("section heading must be ATX");
    let end = lines[heading_index + 1..]
        .iter()
        .position(|line| heading(line).is_some_and(|(next_level, _)| next_level <= level))
        .map(|offset| heading_index + 1 + offset)
        .unwrap_or(lines.len());
    lines[heading_index + 1..end].join("\n")
}

#[test]
fn workflow_docs_describe_mermaid_plan_diagrams_in_all_locales() {
    let documents = [
        include_str!("../../../docs/workflows.md"),
        include_str!("../../../docs/i18n/ja/workflows.ja.md"),
        include_str!("../../../docs/i18n/zh-Hant/workflows.zh-Hant.md"),
    ];
    let mut location_levels = Vec::new();

    for document in documents {
        let lines = document.lines().collect::<Vec<_>>();
        let planning_row = unique_line_index(
            &lines,
            |line| line.contains("`gal planning-check`"),
            "planning-check row",
        );
        for token in [
            "diagram-orientation",
            "diagram-format",
            "<!-- diagram-format: text; owner: \"<owner verbatim>\" -->",
        ] {
            assert!(
                lines[planning_row].contains(token),
                "planning-check row missing {token}"
            );
        }

        let flowcharts_heading = unique_line_index(
            &lines,
            |line| matches!(heading(line), Some((3, title)) if title.contains("text-flowcharts")),
            "level-three text-flowcharts heading",
        );
        let flowcharts = section_body(&lines, flowcharts_heading);
        assert!(
            flowcharts.contains("flowchart TD"),
            "text-flowcharts section missing flowchart TD"
        );

        location_levels.push((
            enclosing_heading_level(&lines, planning_row),
            heading(lines[flowcharts_heading]).unwrap().0,
        ));
    }

    assert!(
        location_levels
            .iter()
            .all(|levels| *levels == location_levels[0]),
        "corresponding locations must use matching heading levels across locales"
    );
}
