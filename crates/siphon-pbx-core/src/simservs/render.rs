//! The canonical simservs document, and the comparison the store uses to enforce that nothing is
//! accepted and then ignored.
//!
//! A write is applied to the stored state, the stored state is rendered back with [`document`], and
//! [`equivalent`] asks whether that rendering says what the write said. It reads both sides canonically:
//! namespaces resolved (a prefix is spelling, a namespace is meaning), whitespace and attribute order
//! ignored, rules and services in a fixed order, and every default filled in, so a document that leaves
//! the no-reply timer out and one that writes `20` are the same document. Anything the model dropped
//! shows up as a difference.

use super::model::{FIXED_FLAGS, NO_REPLY_TIMER_DEFAULT_SECONDS, PresentationBehaviour, Simservs};
use super::selector::{COMMON_POLICY_NAMESPACE, DEFAULT_NAMESPACE};
use super::xml::{Attribute, Element, QualifiedName};

/// The prefixes the rendered document uses, as namespace and prefix.
pub const PREFIXES: [(&str, &str); 1] = [(COMMON_POLICY_NAMESPACE, "cp")];

/// The canonical document for `model`, with an XML declaration.
pub fn document(model: &Simservs) -> String {
    model.to_tree().to_document(&PREFIXES)
}

/// One element of a document, written with the document's prefixes and no declaration: the body of a
/// `GET` of a node selector.
pub fn fragment(element: &Element) -> String {
    element.to_xml(&PREFIXES)
}

fn simservs(local: &str) -> QualifiedName {
    QualifiedName::new(DEFAULT_NAMESPACE, local)
}

fn policy(local: &str) -> QualifiedName {
    QualifiedName::new(COMMON_POLICY_NAMESPACE, local)
}

fn find<'a>(parent: &'a mut Element, name: &QualifiedName) -> Option<&'a mut Element> {
    parent.children.iter_mut().find(|child| &child.name == name)
}

fn ensure(parent: &mut Element, name: QualifiedName) -> &mut Element {
    let position = match parent.children.iter().position(|child| child.name == name) {
        Some(position) => position,
        None => {
            parent.children.push(Element {
                name,
                attributes: Vec::new(),
                children: Vec::new(),
                text: String::new(),
            });
            parent.children.len() - 1
        }
    };
    &mut parent.children[position]
}

fn default_attribute(element: &mut Element, local: &str, value: &str) {
    if element.plain_attribute(local).is_none() {
        element.attributes.push(Attribute {
            name: QualifiedName::unqualified(local),
            value: value.to_owned(),
        });
    }
}

fn default_text(element: &mut Element, value: &str) {
    if element.text.trim().is_empty() && element.children.is_empty() {
        element.text = value.to_owned();
    }
}

/// Fill what the simservs usage leaves to a default, in a document that has the supported shape. A
/// document of any other shape is left as it is: it will not equal a rendering, which is the point.
fn fill_defaults(root: &mut Element) {
    if root.name != simservs("simservs") {
        return;
    }
    default_attribute(
        ensure(root, simservs("originating-identity-presentation")),
        "active",
        "true",
    );

    let restriction = ensure(
        root,
        simservs("originating-identity-presentation-restriction"),
    );
    default_attribute(restriction, "active", "true");
    let behaviour = ensure(restriction, simservs("default-behaviour"));
    default_text(behaviour, PresentationBehaviour::NotRestricted.as_str());

    let barring = ensure(root, simservs("incoming-communication-barring"));
    default_attribute(barring, "active", "true");
    let barring_rules = ensure(barring, policy("ruleset"));
    for rule in barring_rules
        .children
        .iter_mut()
        .filter(|child| child.name == policy("rule"))
    {
        ensure(rule, policy("conditions"));
    }

    let diversion = ensure(root, simservs("communication-diversion"));
    default_attribute(diversion, "active", "true");
    let timer = ensure(diversion, simservs("NoReplyTimer"));
    default_text(timer, &NO_REPLY_TIMER_DEFAULT_SECONDS.to_string());
    let ruleset = ensure(diversion, policy("ruleset"));
    for rule in ruleset
        .children
        .iter_mut()
        .filter(|child| child.name == policy("rule"))
    {
        ensure(rule, policy("conditions"));
        let Some(actions) = find(rule, &policy("actions")) else {
            continue;
        };
        for forward in actions
            .children
            .iter_mut()
            .filter(|child| child.name == simservs("forward-to"))
        {
            for (name, fixed) in FIXED_FLAGS {
                default_text(
                    ensure(forward, simservs(name)),
                    if fixed { "true" } else { "false" },
                );
            }
        }
    }
}

fn canonical_boolean(text: &str) -> String {
    match text.trim() {
        "1" => "true".to_owned(),
        "0" => "false".to_owned(),
        other => other.to_owned(),
    }
}

fn canonical_integer(text: &str) -> String {
    match text.trim().parse::<u64>() {
        Ok(number) => number.to_string(),
        Err(_) => text.trim().to_owned(),
    }
}

fn sort_key(element: &Element) -> (Option<String>, String, String) {
    (
        element.name.namespace.clone(),
        element.name.local.clone(),
        element.plain_attribute("id").unwrap_or_default().to_owned(),
    )
}

fn normalise(element: &mut Element) {
    element.text = if element.children.is_empty() {
        element.text.trim().to_owned()
    } else {
        String::new()
    };
    let local = element.name.local.as_str();
    let in_simservs = element.name.namespace.as_deref() == Some(DEFAULT_NAMESPACE);
    if in_simservs {
        if FIXED_FLAGS.iter().any(|(name, _)| *name == local) {
            element.text = canonical_boolean(&element.text);
        } else if local == "NoReplyTimer" {
            element.text = canonical_integer(&element.text);
        } else if local == "allow" {
            element.text = canonical_boolean(&element.text);
        }
    }
    for attribute in &mut element.attributes {
        if in_simservs && attribute.name.namespace.is_none() && attribute.name.local == "active" {
            attribute.value = canonical_boolean(&attribute.value);
        }
    }
    element.attributes.sort_by(|a, b| a.name.cmp(&b.name));
    for child in &mut element.children {
        normalise(child);
    }
    element.children.sort_by_key(sort_key);
}

/// The canonical form of a tree: defaults filled, whitespace and ordering normalised.
pub fn canonical(tree: &Element) -> Element {
    let mut copy = tree.clone();
    fill_defaults(&mut copy);
    normalise(&mut copy);
    copy
}

/// Whether two trees are the same document once canonical.
pub fn equivalent(left: &Element, right: &Element) -> bool {
    canonical(left) == canonical(right)
}

#[cfg(test)]
mod tests {
    use super::super::model::{
        AnonymousRule, CommunicationDiversion, DiversionCondition, DiversionRule,
        IdentityRestriction, IncomingBarring,
    };
    use super::*;

    fn sample() -> Simservs {
        Simservs {
            communication_diversion: CommunicationDiversion {
                active: true,
                no_reply_timer_seconds: 25,
                rules: vec![
                    DiversionRule {
                        identifier: "busy-rule".to_owned(),
                        condition: DiversionCondition::Busy,
                        deactivated: false,
                        audio_only: true,
                        target: "sip:+15550101@pbx.example.test;user=phone".to_owned(),
                    },
                    DiversionRule {
                        identifier: "always".to_owned(),
                        condition: DiversionCondition::Unconditional,
                        deactivated: true,
                        audio_only: false,
                        target: "tel:+15550100".to_owned(),
                    },
                ],
            },
            identity_restriction: IdentityRestriction {
                active: true,
                default_behaviour: PresentationBehaviour::Restricted,
            },
            incoming_barring: IncomingBarring {
                active: true,
                reject_anonymous: Some(AnonymousRule {
                    identifier: "acr".to_owned(),
                    deactivated: false,
                }),
            },
        }
    }

    #[test]
    fn the_rendered_document_is_exactly_this() {
        let rendered = document(&sample());
        assert_eq!(
            rendered,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<simservs xmlns=\"http://uri.etsi.org/ngn/params/xml/simservs/xcap\" xmlns:cp=\"urn:ietf:params:xml:ns:common-policy\">\n  \
<originating-identity-presentation active=\"true\"/>\n  \
<originating-identity-presentation-restriction active=\"true\">\n    \
<default-behaviour>presentation-restricted</default-behaviour>\n  \
</originating-identity-presentation-restriction>\n  \
<communication-diversion active=\"true\">\n    \
<NoReplyTimer>25</NoReplyTimer>\n    \
<cp:ruleset>\n      \
<cp:rule id=\"always\">\n        \
<cp:conditions>\n          \
<rule-deactivated/>\n        \
</cp:conditions>\n        \
<cp:actions>\n          \
<forward-to>\n            \
<target>tel:+15550100</target>\n          \
</forward-to>\n        \
</cp:actions>\n      \
</cp:rule>\n      \
<cp:rule id=\"busy-rule\">\n        \
<cp:conditions>\n          \
<busy/>\n          \
<media>audio</media>\n        \
</cp:conditions>\n        \
<cp:actions>\n          \
<forward-to>\n            \
<target>sip:+15550101@pbx.example.test;user=phone</target>\n          \
</forward-to>\n        \
</cp:actions>\n      \
</cp:rule>\n    \
</cp:ruleset>\n  \
</communication-diversion>\n  \
<incoming-communication-barring active=\"true\">\n    \
<cp:ruleset>\n      \
<cp:rule id=\"acr\">\n        \
<cp:conditions>\n          \
<anonymous/>\n        \
</cp:conditions>\n        \
<cp:actions>\n          \
<allow>false</allow>\n        \
</cp:actions>\n      \
</cp:rule>\n    \
</cp:ruleset>\n  \
</incoming-communication-barring>\n\
</simservs>\n"
        );
    }

    #[test]
    fn render_parse_render_is_byte_identical_and_the_model_survives() {
        let first = document(&sample());
        let tree = Element::parse(first.as_bytes()).unwrap();
        let model = Simservs::from_tree(&tree).unwrap();
        assert_eq!(document(&model), first);
        // The rules come back in the order they are written: unconditional first.
        assert_eq!(
            model.communication_diversion.rules[0].condition,
            DiversionCondition::Unconditional
        );
        assert_eq!(
            model.communication_diversion.rules[1].condition,
            DiversionCondition::Busy
        );
        let defaults = document(&Simservs::default());
        let again = Simservs::from_tree(&Element::parse(defaults.as_bytes()).unwrap()).unwrap();
        assert_eq!(document(&again), defaults);
    }

    #[test]
    fn a_document_equals_its_rendering_whatever_its_spelling() {
        // The same content with other prefixes, a default-namespace common policy, attributes in a
        // different order, extra whitespace, rules in the other order, `1` for true, and a padded timer.
        let respelled = r#"<?xml version="1.0"?>
<s:simservs xmlns:s="http://uri.etsi.org/ngn/params/xml/simservs/xcap">
  <s:communication-diversion  active="1">
    <s:NoReplyTimer> 025 </s:NoReplyTimer>
    <ruleset xmlns="urn:ietf:params:xml:ns:common-policy">
      <rule id="busy-rule"><conditions><s:media>audio</s:media><s:busy/></conditions>
        <actions><s:forward-to><s:notify-caller>1</s:notify-caller><s:target>
          sip:+15550101@pbx.example.test;user=phone
        </s:target></s:forward-to></actions></rule>
      <rule id="always"><conditions><s:rule-deactivated/></conditions>
        <actions><s:forward-to><s:target>tel:+15550100</s:target></s:forward-to></actions></rule>
    </ruleset>
  </s:communication-diversion>
  <s:originating-identity-presentation-restriction>
    <s:default-behaviour>presentation-restricted</s:default-behaviour>
  </s:originating-identity-presentation-restriction>
  <s:incoming-communication-barring active="1">
    <ruleset xmlns="urn:ietf:params:xml:ns:common-policy">
      <rule id="acr"><conditions><s:anonymous/></conditions>
        <actions><s:allow>0</s:allow></actions></rule>
    </ruleset>
  </s:incoming-communication-barring>
</s:simservs>"#;
        let tree = Element::parse(respelled.as_bytes()).unwrap();
        let model = Simservs::from_tree(&tree).unwrap();
        assert_eq!(model, sample());
        let rendered = Element::parse(document(&model).as_bytes()).unwrap();
        assert!(equivalent(&tree, &rendered));
    }

    #[test]
    fn a_document_that_omits_the_defaults_equals_one_that_writes_them() {
        let bare = Element::parse(format!("<simservs xmlns=\"{DEFAULT_NAMESPACE}\"/>").as_bytes())
            .unwrap();
        let written = Element::parse(document(&Simservs::default()).as_bytes()).unwrap();
        assert!(equivalent(&bare, &written));
        assert_ne!(bare, written);
        // Positive control: a changed default is a difference.
        let mut other = Simservs::default();
        other.communication_diversion.no_reply_timer_seconds = 21;
        let other = Element::parse(document(&other).as_bytes()).unwrap();
        assert!(!equivalent(&bare, &other));
    }

    #[test]
    fn anything_the_model_dropped_is_a_difference() {
        let rendered = Element::parse(document(&sample()).as_bytes()).unwrap();
        // A put document with something extra: the extra element, an extra attribute, other text, a
        // different target, a missing rule.
        let base = document(&sample());
        for (case, changed) in [
            (
                "extra service",
                base.replace(
                    "</simservs>",
                    "<terminating-identity-presentation/></simservs>",
                ),
            ),
            (
                "extra attribute",
                base.replacen("<NoReplyTimer>", "<NoReplyTimer mystery=\"1\">", 1),
            ),
            (
                "other timer",
                base.replace("<NoReplyTimer>25<", "<NoReplyTimer>26<"),
            ),
            (
                "other target",
                base.replace("tel:+15550100", "tel:+15550199"),
            ),
            (
                "flag off its fixed value",
                base.replacen(
                    "<target>tel:+15550100</target>",
                    "<target>tel:+15550100</target><notify-caller>false</notify-caller>",
                    1,
                ),
            ),
            (
                "restriction flipped",
                base.replace("presentation-restricted", "presentation-not-restricted"),
            ),
            (
                "barring rule id",
                base.replace("<cp:rule id=\"acr\">", "<cp:rule id=\"other\">"),
            ),
            (
                "barring allow flipped",
                base.replace("<allow>false</allow>", "<allow>true</allow>"),
            ),
            (
                "barring rule deactivated",
                base.replacen("<anonymous/>", "<anonymous/><rule-deactivated/>", 1),
            ),
        ] {
            let tree = Element::parse(changed.as_bytes()).unwrap();
            assert!(!equivalent(&tree, &rendered), "{case}");
        }
        // Positive control: the unchanged text is equivalent.
        assert!(equivalent(
            &Element::parse(base.as_bytes()).unwrap(),
            &rendered
        ));
    }

    #[test]
    fn a_document_of_another_shape_is_never_filled_into_equality() {
        let other = Element::new("urn:other", "simservs");
        let rendered = Element::parse(document(&Simservs::default()).as_bytes()).unwrap();
        assert!(!equivalent(&other, &rendered));
    }

    #[test]
    fn a_fragment_is_written_with_the_document_prefixes() {
        let tree = Simservs::default().to_tree();
        let ruleset = &tree.children[2].children[1];
        assert_eq!(
            fragment(ruleset),
            "<cp:ruleset xmlns:cp=\"urn:ietf:params:xml:ns:common-policy\"/>"
        );
    }
}
