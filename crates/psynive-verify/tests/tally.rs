use super::*;

fn judgments(text: &str) -> Result<Vec<usize>> {
    let options = ["A", "混合"].map(|mark| JudgeOption {
        mark: mark.into(),
        text: mark.into(),
    });
    parse(text, "0123456789ab", &options, 2)
}

#[test]
fn accepts_only_a_header_and_one_mark_for_each_number() {
    let judgments = judgments("\n  \nid: 0123456789ab\r\n2\tA\r\n\n1   混合\n").unwrap();
    assert_eq!(judgments, [1, 0]);
}

#[test]
fn rejects_invalid_judgments_with_physical_line_numbers() {
    for (line, text) in [
        (1, ""),
        (2, "\nid: 0123456789ac\n1 A\n2 A"),
        (1, "id:0123456789ab\n1 A\n2 A"),
        (3, "id: 0123456789ab\n2 A\n"),
        (4, "id: 0123456789ab\n1 A\n\n1 混合"),
        (2, "id: 0123456789ab\n1 B\n2 A"),
        (3, "id: 0123456789ab\n1 A\n2"),
        (3, "id: 0123456789ab\n1 A\n2 A 説明"),
        (2, "id: 0123456789ab\n 1 A\n2 A"),
        (2, "id: 0123456789ab\n1 A \n2 A"),
        (4, "id: 0123456789ab\n1 A\n2 A\n説明"),
        (4, "id: 0123456789ab\n1 A\n2 A\n合計 2"),
        (2, "id: 0123456789ab\n| 1 | A |\n2 A"),
        (2, "id: 0123456789ab\n0 A\n2 A"),
        (3, "id: 0123456789ab\n1 A\n3 A"),
        (2, "id: 0123456789ab\n+1 A\n2 A"),
        (2, "id: 0123456789ab\n一 A\n2 A"),
    ] {
        let error = judgments(text).unwrap_err().to_string();
        assert!(
            error.starts_with(&format!("Line {line}")),
            "{text:?} → {error}"
        );
    }
}
