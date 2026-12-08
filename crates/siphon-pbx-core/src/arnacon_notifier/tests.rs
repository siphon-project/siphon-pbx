use super::*;

fn call(identity: &str) -> WokenCall {
    WokenCall {
        identity: identity.to_owned(),
        caller_label: "15550100".to_owned(),
        session_id: format!("15550100|{identity}"),
        wallet: Address([1; 20]),
    }
}

fn contracts() -> Contracts {
    Contracts {
        notifier: Address([0xaa; 20]),
        ens_registry: Address([0xbb; 20]),
        name_wrapper: Address([0xcc; 20]),
    }
}

#[test]
fn a_wake_is_taken_once_by_its_own_identity_before_it_expires() {
    let wakes = PendingWakes::default();
    let start = Instant::now();
    let until = start + Duration::from_secs(30);
    wakes.remember("00ff", call("alice.example.global"), until, start);
    // Another identity naming the nonce gets nothing, and leaves it for the right one.
    assert_eq!(wakes.take("00ff", "mallory.example.global", start), None);
    assert_eq!(
        wakes.take("00ff", "alice.example.global", start),
        Some(call("alice.example.global"))
    );
    assert_eq!(wakes.take("00ff", "alice.example.global", start), None);
    // Expired is gone.
    wakes.remember("0100", call("alice.example.global"), until, start);
    assert_eq!(wakes.take("0100", "alice.example.global", until), None);
    // Forgotten is gone.
    wakes.remember("0200", call("alice.example.global"), until, start);
    wakes.forget("0200");
    assert_eq!(wakes.take("0200", "alice.example.global", start), None);
}

/// The steady-state rule for a per-call store: whatever was remembered drains once it has expired, and the
/// store never outgrows its capacity on the way.
#[test]
fn the_pending_wakes_drain_to_empty_and_never_outgrow_their_capacity() {
    let wakes = PendingWakes::default();
    let start = Instant::now();
    for index in 0..(MAX_PENDING_WAKES + 50) {
        wakes.remember(
            &format!("{index:032x}"),
            call("alice.example.global"),
            start + Duration::from_secs(60),
            start,
        );
        assert!(wakes.len() <= MAX_PENDING_WAKES);
    }
    assert_eq!(wakes.len(), MAX_PENDING_WAKES);
    // The next wake after they expired prunes them all first.
    let later = start + Duration::from_secs(61);
    wakes.remember(
        "ffff",
        call("alice.example.global"),
        later + Duration::from_secs(60),
        later,
    );
    assert_eq!(wakes.len(), 1);
    assert!(wakes.take("ffff", "alice.example.global", later).is_some());
    assert!(wakes.is_empty());
}

#[test]
fn every_pusher_signs_with_a_key_of_its_own_and_debug_shows_neither_key_nor_url() {
    let one = ChainPusher::new(
        "https://rpc.example.com/v1/secret-key".to_owned(),
        contracts(),
        Destinations::public(),
    )
    .expect("a pusher");
    let two = ChainPusher::new(
        "https://rpc.example.com/v1/secret-key".to_owned(),
        contracts(),
        Destinations::public(),
    )
    .expect("a pusher");
    assert_ne!(one.signer(), two.signer());
    assert_ne!(one.signer(), Address::ZERO);
    let printed = format!("{one:?}");
    assert!(!printed.contains("secret-key"), "{printed}");
    assert!(printed.contains(&one.signer().to_hex()), "{printed}");
    // What it signs recovers to its own address.
    let local = ProcessLocal {
        key: &one.key,
        random: SystemRandom::new(),
    };
    assert_eq!(
        crate::arnacon_signature::signer_of(&local.sign("a plan step"), "a plan step").ok(),
        Some(one.signer())
    );
}

#[test]
fn it_exists_only_where_arnacon_is_enabled_with_an_rpc_url() {
    assert!(ChainPusher::for_config(&ArnaconConfig::default()).is_none());
    let enabled = ArnaconConfig {
        domain: Some("apps.example.com".to_owned()),
        rpc_url: Some("https://rpc.example.com".to_owned()),
        ..ArnaconConfig::default()
    };
    let pusher = ChainPusher::for_config(&enabled).expect("a pusher");
    assert_eq!(
        Some(pusher.notifier),
        Address::parse(crate::arnacon_config::POLYGON_NOTIFIER)
    );
    assert_eq!(
        Some(pusher.ens_registry),
        Address::parse(crate::arnacon_config::POLYGON_ENS_REGISTRY)
    );
    let no_rpc = ArnaconConfig {
        rpc_url: None,
        ..enabled
    };
    assert!(ChainPusher::for_config(&no_rpc).is_none());
}

/// Apple's push service is reached only over HTTP/2, which this client does not speak: the step fails
/// without anything being sent, and says why.
#[tokio::test]
async fn a_step_to_apples_push_service_fails_without_a_request() {
    let pusher = ChainPusher::new(
        "https://rpc.example.com".to_owned(),
        contracts(),
        Destinations::public(),
    )
    .expect("a pusher");
    let result = pusher
        .send(&HttpCall {
            url: "https://api.push.apple.com/3/device/abc".to_owned(),
            method: "POST".to_owned(),
            content_type: "application/json".to_owned(),
            body: "{}".to_owned(),
            headers: Vec::new(),
            needs_http2: true,
        })
        .await;
    assert_eq!(result.status, None);
    assert!(
        result
            .error
            .as_deref()
            .is_some_and(|error| error.contains("HTTP/2")),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_step_with_a_method_no_push_uses_or_to_a_private_address_is_refused() {
    let pusher = ChainPusher::new(
        "https://rpc.example.com".to_owned(),
        contracts(),
        Destinations::public(),
    )
    .expect("a pusher");
    let step = |url: &str, method: &str| HttpCall {
        url: url.to_owned(),
        method: method.to_owned(),
        content_type: String::new(),
        body: String::new(),
        headers: Vec::new(),
        needs_http2: false,
    };
    let trace = pusher
        .send(&step("https://203.0.113.9/send", "TRACE"))
        .await;
    assert!(
        trace
            .error
            .as_deref()
            .is_some_and(|error| error.contains("TRACE")),
        "{trace:?}"
    );
    // A plan read from the chain may not reach into this network: a loopback address is not public.
    let inside = pusher
        .send(&step("https://127.0.0.1:9/send?key=secret", "POST"))
        .await;
    let error = inside.error.expect("refused");
    assert!(error.contains("not on the public internet"), "{error}");
    assert!(!error.contains("secret"), "{error}");
}
