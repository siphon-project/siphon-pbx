use super::*;

/// A process with fixed randomness, a fixed clock and a signer that says what it signed.
struct Fixed {
    draws: u8,
}

impl Local for Fixed {
    fn random_bytes(&mut self) -> Result<[u8; 16], String> {
        self.draws += 1;
        Ok([self.draws; 16])
    }

    fn unix_seconds(&self) -> u64 {
        1_764_600_000
    }

    fn sign(&self, message: &str) -> String {
        format!("signed({message})")
    }
}

/// A process whose system gives no randomness.
struct Starved;

impl Local for Starved {
    fn random_bytes(&mut self) -> Result<[u8; 16], String> {
        Err("no entropy".to_owned())
    }

    fn unix_seconds(&self) -> u64 {
        0
    }

    fn sign(&self, _: &str) -> String {
        String::new()
    }
}

fn step(method: &str, body: &str) -> PlanStep {
    PlanStep {
        method: method.to_owned(),
        body: body.to_owned(),
        ..PlanStep::default()
    }
}

fn http(url: &str, body: &str) -> PlanStep {
    PlanStep {
        url: url.to_owned(),
        method: "POST".to_owned(),
        content_type: "application/json".to_owned(),
        body: body.to_owned(),
        ..PlanStep::default()
    }
}

fn keyed(mut step: PlanStep, key: &str) -> PlanStep {
    step.placeholder_key = key.to_owned();
    step
}

fn starting(steps: Vec<PlanStep>) -> Execution {
    Execution::new(
        steps,
        vec![
            (MESSAGE.to_owned(), r#"{"type":"offer"}"#.to_owned()),
            (
                TARGET_ADDRESS.to_owned(),
                "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed".to_owned(),
            ),
        ],
    )
}

fn sent(action: Action) -> HttpCall {
    match action {
        Action::Send(call) => call,
        other => panic!("expected a send, got {other:?}"),
    }
}

fn finished(action: Action) -> Outcome {
    match action {
        Action::Finished(outcome) => outcome,
        other => panic!("expected the end, got {other:?}"),
    }
}

fn failed(action: Action) -> String {
    match finished(action) {
        Outcome::Failed { error, .. } => error,
        other => panic!("expected a failure, got {other:?}"),
    }
}

/// The shape of a push service's plan as both references run it: an id and a signature made here, a token
/// exchange whose answer is taken into a placeholder, then the push itself, which carries the message and the
/// wallet. Every placeholder lands where it is named, and the push's answer is the plan's.
#[test]
fn a_token_exchange_then_a_push_runs_in_order_with_every_placeholder_substituted() {
    let mut local = Fixed { draws: 0 };
    let mut execution = starting(vec![
        keyed(step("CLIENT_GENERATE", "uuid_timestamp"), "{{XDATA}}"),
        keyed(step("CLIENT_ETH_SIGN", "{{XDATA}}"), "{{XSIGN}}"),
        PlanStep {
            response_extract_field: "access_token".to_owned(),
            placeholder_key: "{{TOKEN}}".to_owned(),
            headers: r#"{"x-sign":"{{XSIGN}}","x-data":"{{XDATA}}"}"#.to_owned(),
            ..http(
                "https://push.example.com/token",
                r#"{"wallet":"{{TARGET_ADDR}}"}"#,
            )
        },
        PlanStep {
            headers: r#"{"Authorization":"Bearer {{TOKEN}}"}"#.to_owned(),
            ..http(
                "https://push.example.com/send",
                r#"{"to":"{{TARGET_ADDR}}","data":{{MESSAGE}}}"#,
            )
        },
    ]);
    let token = sent(execution.advance(&mut local));
    let xdata = "01010101-0101-0101-0101-010101010101:1764600000";
    assert_eq!(token.url, "https://push.example.com/token");
    assert_eq!(token.method, "POST");
    assert_eq!(
        token.body,
        r#"{"wallet":"0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"}"#
    );
    // Header order carries no meaning in HTTP; they come out by name.
    assert_eq!(
        token.headers,
        [
            ("x-data".to_owned(), xdata.to_owned()),
            ("x-sign".to_owned(), format!("signed({xdata})")),
        ]
    );
    assert!(!token.needs_http2);
    execution.http_answered(HttpResult::answered(
        200,
        r#"{"access_token":"t0ken","expires_in":3600}"#,
    ));
    assert_eq!(execution.placeholder("{{TOKEN}}"), Some("t0ken"));

    let push = sent(execution.advance(&mut local));
    assert_eq!(push.url, "https://push.example.com/send");
    assert_eq!(
        push.headers,
        [("Authorization".to_owned(), "Bearer t0ken".to_owned())]
    );
    assert_eq!(
        push.body,
        r#"{"to":"0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed","data":{"type":"offer"}}"#
    );
    execution.http_answered(HttpResult::answered(200, r#"{"name":"messages/1"}"#));
    assert_eq!(
        finished(execution.advance(&mut local)),
        Outcome::Delivered {
            status: 200,
            body: r#"{"name":"messages/1"}"#.to_owned()
        }
    );
}

#[test]
fn a_failed_step_is_sent_once_more_to_its_fallback_and_the_plan_goes_on_when_that_answers() {
    let mut local = Fixed { draws: 0 };
    let mut execution = starting(vec![PlanStep {
        fallback_url: "https://backup.example.com/send".to_owned(),
        ..http("https://push.example.com/send", "{}")
    }]);
    let first = sent(execution.advance(&mut local));
    assert_eq!(first.url, "https://push.example.com/send");
    execution.http_answered(HttpResult::answered(503, "busy"));
    let second = sent(execution.advance(&mut local));
    assert_eq!(second.url, "https://backup.example.com/send");
    assert_eq!(second.body, first.body);
    execution.http_answered(HttpResult::answered(200, "ok"));
    assert_eq!(
        finished(execution.advance(&mut local)),
        Outcome::Delivered {
            status: 200,
            body: "ok".to_owned()
        }
    );
}

#[test]
fn a_step_that_fails_on_its_fallback_too_ends_the_plan_with_the_fallbacks_status() {
    let mut local = Fixed { draws: 0 };
    let mut execution = starting(vec![
        PlanStep {
            fallback_url: "https://backup.example.com/send".to_owned(),
            ..http("https://push.example.com/send", "{}")
        },
        http("https://push.example.com/never", "{}"),
    ]);
    sent(execution.advance(&mut local));
    execution.http_answered(HttpResult::answered(500, "down"));
    sent(execution.advance(&mut local));
    execution.http_answered(HttpResult::answered(404, "gone"));
    match finished(execution.advance(&mut local)) {
        Outcome::Failed { status, error } => {
            assert_eq!(status, Some(404));
            assert!(error.contains("HTTP step 1 failed (404)"), "{error}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_step_nobody_answered_in_time_without_a_fallback_fails_the_plan_saying_why() {
    let mut local = Fixed { draws: 0 };
    let mut execution = starting(vec![PlanStep {
        response_extract_field: "token".to_owned(),
        placeholder_key: "{{TOKEN}}".to_owned(),
        ..http("https://push.example.com/token", "{}")
    }]);
    sent(execution.advance(&mut local));
    execution.http_answered(HttpResult::unanswered(
        "push.example.com did not answer within 10s",
    ));
    match finished(execution.advance(&mut local)) {
        Outcome::Failed { status, error } => {
            assert_eq!(status, None);
            assert!(error.contains("intermediate step 1 failed"), "{error}");
            assert!(error.contains("within 10s"), "{error}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_condition_that_fails_skips_its_count_and_one_that_holds_skips_nothing() {
    let plan = |condition: &str| {
        starting(vec![
            step("CLIENT_CONDITION", condition),
            http("https://push.example.com/skipped", "{}"),
            http("https://push.example.com/after", "{}"),
        ])
    };
    let mut local = Fixed { draws: 0 };
    for (condition, first_url) in [
        ("eq:a:b:1", "https://push.example.com/after"),
        ("eq:a:a:1", "https://push.example.com/skipped"),
        ("ne:a:a:1", "https://push.example.com/after"),
        ("ne:a:b:1", "https://push.example.com/skipped"),
        // Not a condition: nothing is skipped, as in both references.
        ("lt:a:b:1", "https://push.example.com/skipped"),
        ("eq:a:b", "https://push.example.com/skipped"),
        ("eq:a:b:x", "https://push.example.com/skipped"),
    ] {
        let mut execution = plan(condition);
        assert_eq!(
            sent(execution.advance(&mut local)).url,
            first_url,
            "{condition}"
        );
    }
    // The right-hand side may hold colons of its own past the third.
    assert_eq!(condition_skip("eq:a:b:2:extra"), 0);
    // The placeholders are substituted before the comparison.
    let mut execution = starting(vec![
        step("CLIENT_CONDITION", "eq:{{TARGET_ADDR}}::1"),
        http("https://push.example.com/skipped", "{}"),
        http("https://push.example.com/after", "{}"),
    ]);
    assert_eq!(
        sent(execution.advance(&mut local)).url,
        "https://push.example.com/after"
    );
}

#[test]
fn client_return_ends_the_plan_successfully_with_its_body() {
    let mut local = Fixed { draws: 0 };
    let mut execution = starting(vec![
        step("CLIENT_RETURN", "{{TARGET_ADDR}}"),
        http("https://push.example.com/never", "{}"),
    ]);
    assert_eq!(
        finished(execution.advance(&mut local)),
        Outcome::Delivered {
            status: 200,
            body: "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed".to_owned()
        }
    );
    // Finished is finished: advancing again says the same.
    assert!(matches!(
        execution.advance(&mut local),
        Action::Finished(Outcome::Delivered { .. })
    ));
}

#[test]
fn a_plan_with_no_delivery_step_fails() {
    let mut local = Fixed { draws: 0 };
    assert!(failed(starting(Vec::new()).advance(&mut local)).contains("no final HTTP step"),);
    // An exchange that only extracts is no delivery either.
    let mut execution = starting(vec![PlanStep {
        response_extract_field: "token".to_owned(),
        placeholder_key: "{{TOKEN}}".to_owned(),
        ..http("https://push.example.com/token", "{}")
    }]);
    sent(execution.advance(&mut local));
    execution.http_answered(HttpResult::answered(200, r#"{"token":"x"}"#));
    assert!(failed(execution.advance(&mut local)).contains("no final HTTP step"));
}

/// The Solidity specification's `baz(uint32,bool)` example, written as a plan writes it.
#[test]
fn client_abi_encode_writes_the_specifications_calldata_from_plan_text() {
    let mut local = Fixed { draws: 0 };
    let mut execution = starting(vec![
        keyed(
            step("CLIENT_ABI_ENCODE", "baz(uint32,bool):69:true"),
            "{{CALL}}",
        ),
        keyed(step("CLIENT_ABI_ENCODE", "sam(string):a:b:c"), "{{ONE}}"),
        http("https://push.example.com/send", "{{CALL}}"),
    ]);
    let call = sent(execution.advance(&mut local));
    assert_eq!(
        call.body,
        "0xcdcd77c000000000000000000000000000000000000000000000000000000000000000450000000000000000000000000000000000000000000000000000000000000001"
    );
    // One parameter takes the whole rest, colons included.
    let one = execution.placeholder("{{ONE}}").expect("encoded");
    let decoded =
        arnacon_abi::decode(&[AbiType::String], &unhex(&one[10..]).expect("hex")).expect("decodes");
    assert_eq!(decoded, [AbiValue::String("a:b:c".to_owned())]);
}

#[test]
fn client_abi_encode_that_cannot_encode_fails_the_plan() {
    let mut local = Fixed { draws: 0 };
    for body in [
        "baz(uint32,bool):69",
        "baz(uint8):256",
        "baz(address):0x5AAeb6053F3E94C9b9A09f33669435E7Ef1BeAed",
        "no signature",
        "baz(uint32[]):1",
    ] {
        let error = failed(starting(vec![step("CLIENT_ABI_ENCODE", body)]).advance(&mut local));
        assert!(
            error.contains("CLIENT_ABI_ENCODE failed"),
            "{body}: {error}"
        );
    }
    // The control: a correctly checksummed address encodes.
    let mut fine = starting(vec![
        keyed(
            step(
                "CLIENT_ABI_ENCODE",
                "f(address):0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed",
            ),
            "{{CALL}}",
        ),
        http("https://push.example.com/send", "{{CALL}}"),
    ]);
    assert!(matches!(fine.advance(&mut local), Action::Send(_)));
}

#[test]
fn client_abi_decode_writes_values_the_way_ethers_does() {
    let word = |tail: &str| format!("0x{}{tail}", "0".repeat(64 - tail.len()));
    for (body, expected) in [
        (format!("uint256:{}", word("45")), "69".to_owned()),
        (format!("int8:0x{}", "ff".repeat(32)), "-1".to_owned()),
        (format!("bool:{}", word("1")), "true".to_owned()),
        (
            format!(
                "address:{}",
                word("5aaeb6053f3e94c9b9a09f33669435e7ef1beaed")
            ),
            "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed".to_owned(),
        ),
        (
            format!(
                "bytes3:{}",
                "6162630000000000000000000000000000000000000000000000000000000000"
            ),
            "0x616263".to_owned(),
        ),
    ] {
        let mut local = Fixed { draws: 0 };
        let mut execution = starting(vec![
            keyed(step("CLIENT_ABI_DECODE", &body), "{{VALUE}}"),
            http("https://push.example.com/send", "{{VALUE}}"),
        ]);
        assert_eq!(sent(execution.advance(&mut local)).body, expected, "{body}");
    }
    let mut local = Fixed { draws: 0 };
    let error =
        failed(starting(vec![step("CLIENT_ABI_DECODE", "uint256:0x12")]).advance(&mut local));
    assert!(error.contains("CLIENT_ABI_DECODE failed"), "{error}");
}

#[test]
fn client_json_extract_takes_a_top_level_field_and_leaves_the_placeholder_when_there_is_none() {
    let mut local = Fixed { draws: 0 };
    let mut execution = starting(vec![
        keyed(
            step("CLIENT_JSON_EXTRACT", r#"token:{"token":"abc","n":3}"#),
            "{{TOKEN}}",
        ),
        keyed(
            step("CLIENT_JSON_EXTRACT", r#"n:{"token":"abc","n":3}"#),
            "{{N}}",
        ),
        keyed(
            step("CLIENT_JSON_EXTRACT", r#"missing:{"token":"abc"}"#),
            "{{TOKEN}}",
        ),
        keyed(step("CLIENT_JSON_EXTRACT", "token:not json"), "{{TOKEN}}"),
        http("https://push.example.com/send", "{{TOKEN}} {{N}}"),
    ]);
    assert_eq!(sent(execution.advance(&mut local)).body, "abc 3");
}

#[test]
fn an_extract_field_may_walk_into_nested_objects() {
    assert_eq!(
        extract_field_of(r#"{"data":{"token":"abc"}}"#, "data.token"),
        Some("abc".to_owned())
    );
    assert_eq!(
        extract_field_of(r#"{"token":"abc"}"#, "token"),
        Some("abc".to_owned())
    );
    assert_eq!(extract_field_of(r#"{"token":""}"#, "token"), None);
    assert_eq!(extract_field_of(r#"{"token":null}"#, "token"), None);
    assert_eq!(extract_field_of("not json", "token"), None);
}

#[test]
fn chain_read_asks_for_an_eth_call_and_takes_its_result() {
    let mut local = Fixed { draws: 0 };
    let mut execution = starting(vec![
        keyed(
            step(
                "CHAIN_READ",
                r#"{"chainId":137,"to":"0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed","data":"0x6352211e"}"#,
            ),
            "{{RAW}}",
        ),
        http("https://push.example.com/send", "{{RAW}}"),
    ]);
    let Action::Read(read) = execution.advance(&mut local) else {
        panic!("expected a chain read");
    };
    assert_eq!(read.chain_id, 137);
    assert_eq!(
        Some(read.to),
        Address::parse("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed")
    );
    assert_eq!(read.data, [0x63, 0x52, 0x21, 0x1e]);
    execution.chain_answered(Ok(vec![0xab, 0xcd]));
    assert_eq!(sent(execution.advance(&mut local)).body, "0xabcd");

    let mut refused = starting(vec![step(
        "CHAIN_READ",
        r#"{"chainId":"137","to":"0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed","data":"0x00"}"#,
    )]);
    assert!(matches!(refused.advance(&mut local), Action::Read(_)));
    refused.chain_answered(Err("execution reverted".to_owned()));
    assert!(failed(refused.advance(&mut local)).contains("execution reverted"));

    for body in [
        "not json",
        r#"{"to":"0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed","data":"0x00"}"#,
        r#"{"chainId":137,"data":"0x00"}"#,
        r#"{"chainId":137,"to":"nobody","data":"0x00"}"#,
    ] {
        let error = failed(starting(vec![step("CHAIN_READ", body)]).advance(&mut local));
        assert!(error.contains("CHAIN_READ"), "{body}: {error}");
    }
}

#[test]
fn client_generate_draws_a_hex_id_and_a_failed_draw_fails_the_plan() {
    let mut local = Fixed { draws: 0 };
    let mut execution = starting(vec![
        keyed(step("CLIENT_GENERATE", ""), "{{ID}}"),
        http("https://push.example.com/send", "{{ID}}"),
    ]);
    assert_eq!(sent(execution.advance(&mut local)).body, "01".repeat(16));
    let error = failed(starting(vec![step("CLIENT_GENERATE", "")]).advance(&mut Starved));
    assert!(error.contains("no entropy"), "{error}");
}

#[test]
fn the_method_defaults_to_get_is_upper_cased_and_apples_host_is_marked_http2() {
    let mut local = Fixed { draws: 0 };
    let mut execution = starting(vec![PlanStep {
        url: "https://api.push.apple.com/3/device/{{TARGET_ADDR}}".to_owned(),
        method: "post".to_owned(),
        ..PlanStep::default()
    }]);
    let call = sent(execution.advance(&mut local));
    assert_eq!(call.method, "POST");
    assert!(call.needs_http2);
    let mut execution = starting(vec![PlanStep {
        url: "https://push.example.com/ping".to_owned(),
        ..PlanStep::default()
    }]);
    let call = sent(execution.advance(&mut local));
    assert_eq!(call.method, "GET");
    assert!(!call.needs_http2);
}

#[test]
fn a_message_dropped_raw_into_a_json_string_is_escaped_there() {
    let message = r#"{"type":"offer","sdp":"v=0\r\n"}"#;
    let body = r#"{"data":{"payload":"{{MESSAGE}}"}}"#.replace("{{MESSAGE}}", message);
    let fixed = sanitised_json(&body, message);
    let parsed: serde_json::Value = serde_json::from_str(&fixed).expect("JSON after escaping");
    assert_eq!(parsed["data"]["payload"], message);
    // A body that is JSON already is left as it is.
    let embedded = format!(r#"{{"data":{message}}}"#);
    assert_eq!(sanitised_json(&embedded, message), embedded);
}

#[test]
fn headers_are_a_json_object_or_none() {
    assert_eq!(
        parsed_headers(r#"{"apns-topic":"app","ttl":60}"#),
        [
            ("apns-topic".to_owned(), "app".to_owned()),
            ("ttl".to_owned(), "60".to_owned())
        ]
    );
    assert!(parsed_headers("").is_empty());
    assert!(parsed_headers("[1,2]").is_empty());
    assert!(parsed_headers("{not json").is_empty());
}

#[test]
fn an_answer_nobody_asked_for_ends_the_plan_rather_than_corrupting_it() {
    let mut local = Fixed { draws: 0 };
    let mut execution = starting(vec![http("https://push.example.com/send", "{}")]);
    execution.http_answered(HttpResult::answered(200, "stray"));
    assert!(failed(execution.advance(&mut local)).contains("nothing asked for"));
    let mut execution = starting(vec![http("https://push.example.com/send", "{}")]);
    execution.chain_answered(Ok(Vec::new()));
    assert!(failed(execution.advance(&mut local)).contains("nothing asked for"));
}

/// The notifier's answer type as the specification lays it out: an array of tuples of strings. Built word by
/// word from the specification's rules (each dynamic member an offset from the start of its own tuple), so
/// the decoder is checked against the layout, not against its own encoder.
#[test]
fn a_plan_is_read_from_the_notifiers_answer() {
    fn word(value: usize) -> String {
        format!("{value:064x}")
    }
    fn text(value: &str) -> String {
        let mut hex = crate::arnacon_signature::hex(value.as_bytes());
        hex.push_str(&"0".repeat((64 - hex.len() % 64) % 64));
        format!("{}{hex}", word(value.len()))
    }
    let fields = [
        "https://push.example.com/send",
        "POST",
        "application/json",
        "{}",
        "",
        "",
        "",
        "",
    ];
    // One tuple: eight offsets, then each string's length and padded bytes.
    let mut tuple_head = String::new();
    let mut tuple_tail = String::new();
    for field in fields {
        tuple_head.push_str(&word(8 * 32 + tuple_tail.len() / 2));
        tuple_tail.push_str(&text(field));
    }
    // The answer: the array's offset, its length, the one tuple's offset (from the start of the elements),
    // then the tuple.
    let answer = format!(
        "{}{}{}{tuple_head}{tuple_tail}",
        word(32),
        word(1),
        word(32)
    );
    let steps = plan_from_answer(&unhex(&answer).expect("hex")).expect("a plan");
    assert_eq!(
        steps,
        [PlanStep {
            url: "https://push.example.com/send".to_owned(),
            method: "POST".to_owned(),
            content_type: "application/json".to_owned(),
            body: "{}".to_owned(),
            ..PlanStep::default()
        }]
    );
    // An empty plan is an empty array.
    let empty = format!("{}{}", word(32), word(0));
    assert_eq!(
        plan_from_answer(&unhex(&empty).expect("hex")),
        Ok(Vec::new())
    );
    // What is not that shape is refused.
    assert!(plan_from_answer(&[0u8; 31]).is_err());
}

#[test]
fn a_plan_longer_than_the_limit_is_refused() {
    let step = AbiValue::Tuple(vec![AbiValue::String(String::new()); 8]);
    let data = arnacon_abi::encode(
        &[plan_type()],
        &[AbiValue::Array(vec![step; MAX_STEPS + 1])],
    )
    .expect("encodes");
    assert_eq!(
        plan_from_answer(&data),
        Err(PlanError::TooLong(MAX_STEPS + 1))
    );
}

#[test]
fn the_plan_call_names_the_notifiers_function_and_its_four_arguments() {
    let data = plan_call(
        "alice.example.global",
        "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed",
        "{}",
        NOTIFICATION_CANCEL,
    );
    assert_eq!(
        data[..4],
        crate::arnacon_signature::keccak256(b"getApplicationTokenPlan(string,string,string,uint8)")
            [..4]
    );
    let mut kind = [0u8; 32];
    kind[31] = 2;
    assert_eq!(
        arnacon_abi::decode(
            &AbiType::parse_list("string,string,string,uint8").expect("types"),
            &data[4..]
        )
        .expect("decodes"),
        [
            AbiValue::String("alice.example.global".to_owned()),
            AbiValue::String("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed".to_owned()),
            AbiValue::String("{}".to_owned()),
            AbiValue::Uint(kind),
        ]
    );
}

/// The offer push in the Python reference's shape and order, and its cancel.
#[test]
fn the_pushes_carry_the_reference_fields_in_the_reference_order() {
    let candidates = [
        serde_json::json!({"candidate": "candidate:1 1 udp 1 192.0.2.1 9 typ host", "sdpMid": "0", "sdpMLineIndex": 0}),
    ];
    let offer = message_of(&OfferPush {
        kind: "offer",
        from: caller_handle("+15550100"),
        to: "alice.example.global",
        session_id: "15550100|alice.example.global",
        sdp: "v=0\r\n",
        candidates: &candidates,
        is_call: true,
        call_nonce: "00ff",
        label: Some("15550100".to_owned()),
        caller_name: Some("Front Desk".to_owned()),
        multiring: false,
    });
    assert_eq!(
        offer,
        r#"{"type":"offer","from":"15550100","to":"alice.example.global","sessionId":"15550100|alice.example.global","sdp":"v=0\r\n","candidates":[{"candidate":"candidate:1 1 udp 1 192.0.2.1 9 typ host","sdpMLineIndex":0,"sdpMid":"0"}],"isCall":true,"callNonce":"00ff","label":"15550100","callerName":"Front Desk","multiring":false}"#
    );
    let cancel = message_of(&CancelPush {
        kind: "cancel",
        from: None,
        to: "alice.example.global",
        session_id: None,
        call_nonce: "00ff",
        is_call: false,
        reason: "caller-cancelled",
    });
    assert_eq!(
        cancel,
        r#"{"type":"cancel","to":"alice.example.global","callNonce":"00ff","isCall":false,"reason":"caller-cancelled"}"#
    );
}

#[test]
fn the_caller_is_shown_as_the_reference_shows_it() {
    for (caller, handle) in [
        ("+15550100", "15550100"),
        ("sip:+15550100@pbx.example.com;user=phone", "15550100"),
        ("201", "201"),
        ("*21", "*21"),
        ("alice.example.global", "alice"),
        ("+1 (555) 0100", "15550100"),
        ("", ""),
    ] {
        assert_eq!(caller_handle(caller), handle, "{caller}");
    }
    assert_eq!(identity_label("sip:+15550100@pbx.example.com"), "+15550100");
}

/// The plan Arnacon's default notifier answers, step for step as read from it on 2026-12-08, with its hosts,
/// contract address and project replaced: the device's push route is read from a confidential-compute
/// chain over JSON-RPC, then either a VoIP push (to a host only HTTP/2 reaches, with a fallback) or a token
/// exchange and a data push, by device type. The contract writes the message into the push bodies itself,
/// raw, which is why a body with a real offer in it is JSON only after the Python reference's escaping.
fn reference_plan(message: &str) -> Vec<PlanStep> {
    let local = |method: &str, body: &str, key: &str| PlanStep {
        method: method.to_owned(),
        body: body.to_owned(),
        placeholder_key: key.to_owned(),
        ..PlanStep::default()
    };
    let post = |url: &str, content_type: &str, body: &str, headers: &str| PlanStep {
        url: url.to_owned(),
        method: "POST".to_owned(),
        content_type: content_type.to_owned(),
        body: body.to_owned(),
        headers: headers.to_owned(),
        ..PlanStep::default()
    };
    let bearer = r#"{"Authorization":"Bearer {{ACCESS_TOKEN}}"}"#;
    vec![
        local(
            "CLIENT_ABI_ENCODE",
            "getSignalingData(address,uint8):{{TARGET_ADDR}}:0",
            "{{SIGNALING_CALLDATA}}",
        ),
        PlanStep {
            response_extract_field: "result".to_owned(),
            placeholder_key: "{{RAW_HEX}}".to_owned(),
            ..post(
                "https://confidential-rpc.example.com",
                "application/json",
                r#"{"jsonrpc":"2.0","method":"eth_call","params":[{"to":"0x00000000000000000000000000000000000000c0","data":"{{SIGNALING_CALLDATA}}"},"latest"],"id":1}"#,
                "{}",
            )
        },
        local("CLIENT_ABI_DECODE", "string:{{RAW_HEX}}", "{{DATA}}"),
        local("CLIENT_JSON_EXTRACT", "route:{{DATA}}", "{{ROUTE}}"),
        local("CLIENT_CONDITION", "eq:{{ROUTE}}:apns_voip:4", ""),
        local("CLIENT_JSON_EXTRACT", "apnsUrl:{{DATA}}", "{{APNS_URL}}"),
        local(
            "CLIENT_JSON_EXTRACT",
            "apnsFallback:{{DATA}}",
            "{{APNS_FALLBACK}}",
        ),
        local(
            "CLIENT_JSON_EXTRACT",
            "apnsHeaders:{{DATA}}",
            "{{APNS_HEADERS}}",
        ),
        PlanStep {
            fallback_url: "{{APNS_FALLBACK}}".to_owned(),
            ..post(
                "{{APNS_URL}}",
                "application/json",
                message,
                "{{APNS_HEADERS}}",
            )
        },
        local("CLIENT_CONDITION", "ne:{{ROUTE}}:apns_voip:9", ""),
        local(
            "CLIENT_JSON_EXTRACT",
            "oauthBody:{{DATA}}",
            "{{OAUTH_BODY}}",
        ),
        PlanStep {
            response_extract_field: "access_token".to_owned(),
            placeholder_key: "{{ACCESS_TOKEN}}".to_owned(),
            ..post(
                "https://oauth.example.com/token",
                "application/x-www-form-urlencoded",
                "{{OAUTH_BODY}}",
                "{}",
            )
        },
        local("CLIENT_JSON_EXTRACT", "fcmUrl:{{DATA}}", "{{FCM_URL}}"),
        local("CLIENT_JSON_EXTRACT", "fcmToken:{{DATA}}", "{{FCM_TOKEN}}"),
        local(
            "CLIENT_JSON_EXTRACT",
            "deviceType:{{DATA}}",
            "{{DEVICE_TYPE}}",
        ),
        local("CLIENT_CONDITION", "eq:{{DEVICE_TYPE}}:1:1", ""),
        post(
            "{{FCM_URL}}",
            "application/json",
            &format!(
                r#"{{"message":{{"token":"{{{{FCM_TOKEN}}}}","data":{{"body":"{message}"}},"apns":{{"headers":{{"apns-priority":"5"}},"payload":{{"aps":{{"content-available":1}}}}}}}}}}"#
            ),
            bearer,
        ),
        local("CLIENT_CONDITION", "eq:{{DEVICE_TYPE}}:0:1", ""),
        post(
            "{{FCM_URL}}",
            "application/json",
            &format!(
                r#"{{"message":{{"token":"{{{{FCM_TOKEN}}}}","data":{{"body":"{message}","action":"SIGNALING"}},"android":{{"priority":"high"}}}}}}"#
            ),
            bearer,
        ),
        local("CLIENT_CONDITION", "eq:{{ROUTE}}:apns_voip:1", ""),
        local("CLIENT_RETURN", r#"{"ok":true,"route":"apns_voip"}"#, ""),
        local("CLIENT_CONDITION", "eq:{{ROUTE}}:fcm:1", ""),
        local("CLIENT_RETURN", r#"{"ok":true,"route":"fcm"}"#, ""),
        post(
            "https://fcm.example.com/v1/projects/example/messages:send",
            "application/json",
            &format!(
                r#"{{"callee":"0x0000000000000000000000000000000000000000","ens":"alice.example.global","domain":"","arnaconAddress":"{{{{TARGET_ADDR}}}}","message":"{message}"}}"#
            ),
            "{}",
        ),
    ]
}

/// The confidential chain's answer: the device's route record, as an ABI string inside a JSON-RPC result.
fn signaling_answer(record: serde_json::Value) -> String {
    let encoded = arnacon_abi::encode(&[AbiType::String], &[AbiValue::String(record.to_string())])
        .expect("encodes");
    serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": format!("0x{}", crate::arnacon_signature::hex(&encoded))})
        .to_string()
}

const OFFER: &str =
    r#"{"type":"offer","from":"15550100","to":"alice.example.global","sdp":"v=0\r\n"}"#;

fn reference_run() -> Execution {
    Execution::new(
        reference_plan(OFFER),
        vec![
            (MESSAGE.to_owned(), OFFER.to_owned()),
            (
                TARGET_ADDRESS.to_owned(),
                "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed".to_owned(),
            ),
        ],
    )
}

#[test]
fn the_reference_plan_wakes_an_android_device_with_a_token_exchange_and_a_data_push() {
    let mut local = Fixed { draws: 0 };
    let mut execution = reference_run();
    let lookup = sent(execution.advance(&mut local));
    assert_eq!(lookup.url, "https://confidential-rpc.example.com");
    // The lookup carries getSignalingData(wallet, 0), encoded here.
    let request: serde_json::Value = serde_json::from_str(&lookup.body).expect("JSON-RPC");
    let calldata = request["params"][0]["data"].as_str().expect("data");
    assert_eq!(
        &calldata[..10],
        format!(
            "0x{}",
            crate::arnacon_signature::hex(
                &crate::arnacon_signature::keccak256(b"getSignalingData(address,uint8)")[..4]
            )
        )
    );
    assert!(calldata.ends_with(&format!(
        "{}{}",
        "5aaeb6053f3e94c9b9a09f33669435e7ef1beaed",
        "0".repeat(64)
    )));
    execution.http_answered(HttpResult::answered(
        200,
        signaling_answer(serde_json::json!({
            "route": "fcm", "oauthBody": "grant_type=assertion&assertion=jwt",
            "fcmUrl": "https://push.example.com/send", "fcmToken": "device-token", "deviceType": 0
        })),
    ));
    let token = sent(execution.advance(&mut local));
    assert_eq!(token.url, "https://oauth.example.com/token");
    assert_eq!(token.content_type, "application/x-www-form-urlencoded");
    assert_eq!(token.body, "grant_type=assertion&assertion=jwt");
    execution.http_answered(HttpResult::answered(200, r#"{"access_token":"t0ken"}"#));
    // Device type 0 skips the iOS data push and sends the Android one.
    let push = sent(execution.advance(&mut local));
    assert_eq!(push.url, "https://push.example.com/send");
    assert_eq!(
        push.headers,
        [("Authorization".to_owned(), "Bearer t0ken".to_owned())]
    );
    let body: serde_json::Value =
        serde_json::from_str(&push.body).expect("the push body is JSON once the offer is escaped");
    assert_eq!(body["message"]["token"], "device-token");
    assert_eq!(body["message"]["data"]["action"], "SIGNALING");
    assert_eq!(body["message"]["data"]["body"], OFFER);
    execution.http_answered(HttpResult::answered(200, r#"{"name":"messages/1"}"#));
    assert_eq!(
        finished(execution.advance(&mut local)),
        Outcome::Delivered {
            status: 200,
            body: r#"{"ok":true,"route":"fcm"}"#.to_owned()
        }
    );
}

#[test]
fn the_reference_plan_falls_back_from_the_http2_only_voip_push_and_ends_on_its_route() {
    let mut local = Fixed { draws: 0 };
    let mut execution = reference_run();
    sent(execution.advance(&mut local));
    execution.http_answered(HttpResult::answered(
        200,
        signaling_answer(serde_json::json!({
            "route": "apns_voip",
            "apnsUrl": "https://api.push.apple.com/3/device/abc",
            "apnsFallback": "https://relay.example.com/voip",
            "apnsHeaders": {"apns-topic": "app.voip", "apns-push-type": "voip"}
        })),
    ));
    let voip = sent(execution.advance(&mut local));
    assert!(voip.needs_http2);
    assert_eq!(
        voip.headers,
        [
            ("apns-push-type".to_owned(), "voip".to_owned()),
            ("apns-topic".to_owned(), "app.voip".to_owned())
        ]
    );
    // The body is the message itself, which is JSON already.
    assert_eq!(voip.body, OFFER);
    execution.http_answered(HttpResult::unanswered("only HTTP/2"));
    let relay = sent(execution.advance(&mut local));
    assert_eq!(relay.url, "https://relay.example.com/voip");
    assert!(!relay.needs_http2);
    execution.http_answered(HttpResult::answered(200, "{}"));
    assert_eq!(
        finished(execution.advance(&mut local)),
        Outcome::Delivered {
            status: 200,
            body: r#"{"ok":true,"route":"apns_voip"}"#.to_owned()
        }
    );
}

#[test]
fn the_reference_plan_fails_when_the_voip_push_and_its_fallback_both_fail() {
    let mut local = Fixed { draws: 0 };
    let mut execution = reference_run();
    sent(execution.advance(&mut local));
    execution.http_answered(HttpResult::answered(
        200,
        signaling_answer(serde_json::json!({
            "route": "apns_voip",
            "apnsUrl": "https://api.push.apple.com/3/device/abc",
            "apnsFallback": "https://relay.example.com/voip",
            "apnsHeaders": {}
        })),
    ));
    sent(execution.advance(&mut local));
    execution.http_answered(HttpResult::unanswered("only HTTP/2"));
    sent(execution.advance(&mut local));
    execution.http_answered(HttpResult::answered(502, "bad gateway"));
    match finished(execution.advance(&mut local)) {
        Outcome::Failed { status, error } => {
            assert_eq!(status, Some(502));
            assert!(error.contains("HTTP step 9 failed (502)"), "{error}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_reference_plan_fails_when_the_route_lookup_fails() {
    let mut local = Fixed { draws: 0 };
    let mut execution = reference_run();
    sent(execution.advance(&mut local));
    execution.http_answered(HttpResult::answered(429, "slow down"));
    match finished(execution.advance(&mut local)) {
        Outcome::Failed { status, error } => {
            assert_eq!(status, Some(429));
            assert!(
                error.contains("intermediate step 2 failed (429)"),
                "{error}"
            );
        }
        other => panic!("{other:?}"),
    }
}
