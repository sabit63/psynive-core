use super::*;

impl ConsolidationMaterial {
    pub(crate) fn candidates(&self) -> Vec<(BeliefId, u32)> {
        let MaterialInput::Merge(input) = &self.input else {
            panic!("expected merge")
        };
        input.candidates.iter().map(|c| (c.id, c.backing)).collect()
    }
}

#[test]
fn consolidation_example() {
    let mut input = Input {
        learning_direction: None,
        candidates: vec![
            Candidate {
                id: BeliefId(30),
                partner: "p1".into(),
                backing: 2,
                statement: "Alice weighs options.".into(),
                related: vec![Related {
                    id: BeliefId(2),
                    statement: "Only on weekends.".into(),
                }],
            },
            Candidate {
                id: BeliefId(71),
                partner: "p2".into(),
                backing: 1,
                statement: "Bob compares options.".into(),
                related: vec![],
            },
        ],
        merged: vec![Merged {
            id: BeliefId(14),
            statement: "Ask first.".into(),
        }],
        seeds: vec!["Listen.".into()],
        units: vec![2, 1],
    };
    let plain = MaterialInput::Merge(input.clone()).request();
    assert_eq!(
        plain.instructions,
        include_str!("../../prompts/consolidation_instructions.md")
    );
    assert!(!plain.instructions.contains("learning_direction"));
    assert_eq!(
        plain.input,
        "# Input data

## candidates

### b1

- partner: `p1`
- backing: 2

```text
Alice weighs options.
```

#### related

```text
Only on weekends.
```

### b2

- partner: `p2`
- backing: 1

```text
Bob compares options.
```

## rules

```text
Ask first.
```

## seeds

```text
Listen.
```
"
    );
    let original = plain.input;
    let considered = input.considered_json().unwrap();
    assert_eq!(considered, "[[[30,2],[71,1]],[14],[2,1]]");
    input.learning_direction = Some("Learn ```".into());
    let directed = MaterialInput::Merge(input.clone()).request();
    assert!(directed.instructions.starts_with(plain.instructions));
    assert!(directed.instructions.contains("## learning_direction"));
    assert_eq!(
        directed
            .instructions
            .matches("When in doubt, do not consolidate.")
            .count(),
        1
    );
    assert_eq!(
        directed.input,
        format!("{original}\n## learning_direction\n\n````text\nLearn ```\n````\n")
    );
    assert_eq!(input.considered_json().unwrap(), considered);
    let items = input
        .validate(r#"{"create":[{"statement":"Compare options.","sources":["b2","b1"]}]}"#)
        .unwrap();
    assert_eq!(items[0].sources, [BeliefId(71), BeliefId(30)]);
}
