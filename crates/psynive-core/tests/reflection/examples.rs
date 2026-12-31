use super::*;

impl Psynive {
    pub(crate) fn trimmed_example(&self, omitted: &[BeliefId]) -> String {
        let first = self.pending_partner_first("alice").unwrap().unwrap();
        let window = self
            .reflection_window(&first, std::slice::from_ref(&first), &Cancel::new())
            .unwrap();
        let mut beliefs = self.open_beliefs("alice").unwrap().beliefs;
        beliefs.retain(|b| {
            !omitted.contains(&b.id)
                && (b.is_seed
                    || b.status != BeliefStatus::Hypothesis
                    || b.scope != BeliefScope::Global)
        });
        let start = window
            .conversation
            .iter()
            .position(|m| m.trace.is_some())
            .unwrap();
        ReflectionView {
            seed: &self.seed().unwrap(),
            beliefs: &beliefs,
            earlier: &[],
            conversation: &window.conversation[start..],
            targets: &window.targets,
        }
        .render()
        .0
    }
}

#[test]
fn reflection_example() {
    let seed = crate::tests::detailed_seed();
    let belief = |id, statement: &str, scope, status| Belief {
        id: BeliefId(id),
        statement: statement.into(),
        scope,
        status,
        is_seed: id == 17,
        revisable: id == 17,
        replaces: None,
        created_at: 0,
        evidence: Default::default(),
    };
    let partner = BeliefScope::Partner("alice".into());
    let mut beliefs = [
        belief(17, "Listen.", BeliefScope::Global, BeliefStatus::Contested),
        belief(23, "Ask first.", BeliefScope::Global, BeliefStatus::Active),
        belief(45, "Tea.", partner.clone(), BeliefStatus::Contested),
        belief(90, "Coffee.", partner, BeliefStatus::Hypothesis),
    ];
    beliefs[2].replaces = Some(BeliefId(9));
    beliefs[3].replaces = Some(BeliefId(45));
    beliefs[3].evidence.support.traces = 2;
    let earlier = [EarlierUtterance {
        trace_id: TraceId(72),
        utterance: Message {
            input_id: InputId::from_bytes([1; 16]),
            speaker: "alice".into(),
            text: "Tea?".into(),
            occurred_at: 1,
        },
        preceding: None,
        following: None,
    }];
    let conversation = [
        ConversationMessage {
            trace: Some(TraceId(73)),
            speaker: "partner",
            text: "Hello.".into(),
        },
        ConversationMessage {
            trace: Some(TraceId(74)),
            speaker: "partner",
            text: "Coffee now.".into(),
        },
        ConversationMessage {
            trace: None,
            speaker: "persona",
            text: "OK.".into(),
        },
    ];
    let (input, handles) = ReflectionView {
        seed: &seed,
        beliefs: &beliefs,
        earlier: &earlier,
        conversation: &conversation,
        targets: &[TraceId(74)],
    }
    .render();
    assert_eq!(
        input,
        "# Input data

- persona: `Aoi`

## values

### v1

```text
rest
```

## beliefs

### b1

- kind: `seed`

```text
Listen.
```

### b2

- kind: `rule`

```text
Ask first.
```

### b3

- kind: `partner`

```text
Tea.
```

### b4

- kind: `hypothesis`
- support: 2
- replaces: `b3`

```text
Coffee.
```

## earlier

### m1

- speaker: `partner`

```text
Tea?
```

## conversation

### context

- speaker: `partner`

```text
Hello.
```

### m2

- speaker: `partner`

```text
Coffee now.
```

### context

- speaker: `persona`

```text
OK.
```
"
    );
    assert_eq!(
        handles.messages,
        HashMap::from([("m1".into(), TraceId(72)), ("m2".into(), TraceId(74))])
    );
    assert_eq!(handles.beliefs["b3"], BeliefId(45));
    assert_eq!(handles.values["v1"], "rest");
}

#[test]
fn shared_instructions_replace_only_conversation_and_speaker_rules() {
    let start = "- `## earlier`";
    let end = "\nRules for `m` handles";
    for marker in [start, end] {
        assert_eq!(REFLECTION_INSTRUCTIONS.matches(marker).count(), 1);
    }
    let (prefix, rest) = REFLECTION_INSTRUCTIONS.split_once(start).unwrap();
    let (speakers, suffix) = rest.split_once(end).unwrap();
    assert!(speakers.contains("Each message has a `speaker`"));
    let shared = include_str!("../../prompts/shared_reflection_speakers.md");
    assert_eq!(
        *SHARED_REFLECTION_INSTRUCTIONS,
        format!("{prefix}{shared}{end}{suffix}")
    );
}

#[test]
fn output_examples_match_their_response_schemas() {
    use serde_json::Value;
    // Check the schema keywords used by these two examples, including handle patterns.
    fn matches_schema(value: &Value, schema: &Value) -> bool {
        if let Some(options) = schema["anyOf"].as_array() {
            return options.iter().any(|s| matches_schema(value, s));
        }
        match schema["type"].as_str().unwrap() {
            "object" => value.as_object().is_some_and(|fields| {
                let props = schema["properties"].as_object().unwrap();
                schema["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|name| fields.contains_key(name.as_str().unwrap()))
                    && fields
                        .iter()
                        .all(|(name, v)| props.get(name).is_some_and(|s| matches_schema(v, s)))
            }),
            "array" => value
                .as_array()
                .is_some_and(|items| items.iter().all(|v| matches_schema(v, &schema["items"]))),
            "null" => value.is_null(),
            "string" => value.as_str().is_some_and(|text| {
                if let Some(pattern) = schema["pattern"].as_str() {
                    let prefix = pattern
                        .strip_prefix('^')
                        .unwrap()
                        .strip_suffix("[1-9][0-9]*$")
                        .unwrap();
                    return text.strip_prefix(prefix).is_some_and(|n| {
                        !n.is_empty()
                            && !n.starts_with('0')
                            && n.bytes().all(|b| b.is_ascii_digit())
                    });
                }
                schema["enum"]
                    .as_array()
                    .is_none_or(|options| options.contains(value))
            }),
            other => panic!("unexpected type {other}"),
        }
    }
    for request in [
        ReflectionRequest::reflection(String::new(), 1, 1),
        crate::consolidation::seed_consolidation_request(&crate::tests::detailed_seed()),
    ] {
        let schema = serde_json::from_str(request.response_schema).unwrap();
        let output = request.instructions.split_once("# Output").unwrap().1;
        let mut examples = output.split("```json").skip(1).peekable();
        assert!(examples.peek().is_some());
        for example in examples {
            let value = serde_json::from_str(example.split_once("```").unwrap().0).unwrap();
            assert!(matches_schema(&value, &schema), "{value}");
        }
    }
}
