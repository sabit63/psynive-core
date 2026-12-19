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
