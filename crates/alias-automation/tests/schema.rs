//! The JSON Schemas in `schema/v1/` say what the code does: every example
//! in `automation.md` fits them, and so does what the code writes; and
//! they take and refuse the same requests as the parser, but for what a
//! schema can't say: that a time exists, that a key isn't a control
//! character, and which actions the app has.

use alias_automation::host::Host;
use alias_automation::json::{self, Value};
use alias_automation::protocol::{self, ImageFormat, State};
use alias_automation::testing::StandIn;

const REQUEST: &str = include_str!("../schema/v1/request.json");
const ANSWER: &str = include_str!("../schema/v1/answer.json");
const NODE: &str = include_str!("../schema/v1/node.json");
const DOC: &str = include_str!("../automation.md");

fn schema(text: &str) -> Value {
    json::parse(text).expect("the schema is JSON")
}

/// Whether `v` fits the schema `s` of the document `root`, or where it
/// doesn't. Only the keywords these schemas use: any other is a panic, so
/// none is ever skipped.
fn fits(root: &Value, s: &Value, v: &Value) -> Result<(), String> {
    let rules = match s {
        Value::Bool(true) => return Ok(()),
        Value::Bool(false) => return Err("not allowed".into()),
        Value::Obj(rules) => rules,
        _ => panic!("not a schema: {s:?}"),
    };
    let check = |ok: bool, what: &str| {
        if ok {
            Ok(())
        } else {
            Err(format!("{v:?}: {what}"))
        }
    };
    let names = |r: &Value| -> Vec<String> {
        let list = r.as_arr().unwrap();
        list.iter().map(|n| n.as_str().unwrap().into()).collect()
    };
    let has = |k: &str| v.get(k).is_some();
    let none = Vec::new();
    let members = match v {
        Value::Obj(m) => m,
        _ => &none,
    };
    let props = s.get("properties");
    for (rule, r) in rules {
        match rule.as_str() {
            "$schema" | "$id" | "$defs" | "title" => {}
            "$ref" => match r.as_str().unwrap() {
                "node.json" => {
                    let node = schema(NODE);
                    fits(&node, &node, v)?;
                }
                local => {
                    let name = local.strip_prefix("#/$defs/").unwrap();
                    let to = root.get("$defs").and_then(|d| d.get(name)).unwrap();
                    fits(root, to, v)?;
                }
            },
            "type" => {
                let is = |t: &str| match t {
                    "object" => matches!(v, Value::Obj(_)),
                    "array" => matches!(v, Value::Arr(_)),
                    "string" => matches!(v, Value::Str(_)),
                    "boolean" => matches!(v, Value::Bool(_)),
                    "null" => matches!(v, Value::Null),
                    "number" => matches!(v, Value::Num(_)),
                    "integer" => v.as_f64().is_some_and(|n| n.fract() == 0.0),
                    _ => panic!("type {t}"),
                };
                let ok = match r {
                    Value::Str(t) => is(t),
                    _ => names(r).iter().any(|t| is(t)),
                };
                check(ok, &format!("isn't {r:?}"))?;
            }
            "const" => check(v == r, "not the constant")?,
            "enum" => check(r.as_arr().unwrap().contains(v), "not in the enum")?,
            "minimum" => check(v.as_f64().is_none_or(|n| n >= r.as_f64().unwrap()), rule)?,
            "maximum" => check(v.as_f64().is_none_or(|n| n <= r.as_f64().unwrap()), rule)?,
            "minLength" | "maxLength" | "minItems" | "maxItems" => {
                let n = match (v, rule.ends_with("Length")) {
                    (Value::Str(t), true) => t.chars().count(),
                    (Value::Arr(a), false) => a.len(),
                    _ => continue,
                };
                let limit = r.as_index().unwrap() as usize;
                let min = rule.starts_with("min");
                check(if min { n >= limit } else { n <= limit }, rule)?;
            }
            "items" => {
                for item in v.as_arr().unwrap_or_default() {
                    fits(root, r, item)?;
                }
            }
            "required" => {
                for k in names(r) {
                    check(has(&k), &format!("no {k:?}"))?;
                }
            }
            "properties" => {
                for (k, v) in members {
                    if let Some(s) = r.get(k) {
                        fits(root, s, v).map_err(|e| format!("{k}: {e}"))?;
                    }
                }
            }
            "additionalProperties" => {
                assert_eq!(r, &Value::Bool(false));
                for (k, _) in members {
                    let known = props.is_some_and(|p| p.get(k).is_some());
                    check(known, &format!("{k:?} isn't known"))?;
                }
            }
            "propertyNames" => {
                for (k, _) in members {
                    fits(root, r, &Value::Str(k.clone()))?;
                }
            }
            "not" => check(fits(root, r, v).is_err(), "fits what it mustn't")?,
            "oneOf" => {
                let all: Vec<_> = r
                    .as_arr()
                    .unwrap()
                    .iter()
                    .map(|s| fits(root, s, v))
                    .collect();
                let n = all.iter().filter(|r| r.is_ok()).count();
                check(n == 1, &format!("fits {n} of {all:?}"))?;
            }
            other => panic!("this checker doesn't know {other:?}"),
        }
    }
    Ok(())
}

fn is_request(v: &Value) -> Result<(), String> {
    let s = schema(REQUEST);
    fits(&s, &s, v)
}

fn is_answer(v: &Value) -> Result<(), String> {
    let s = schema(ANSWER);
    fits(&s, &s, v)
}

#[test]
fn every_example_in_the_document_fits() {
    // Every ```json block is messages, one a line (the log's is marked by
    // its "event"); and every code span that starts like a message is one.
    let mut examples: Vec<&str> = Vec::new();
    for block in DOC.split("```json\n").skip(1) {
        examples.extend(block.split("```").next().unwrap().lines());
    }
    let blocks = examples.len();
    examples.extend(
        DOC.split('`')
            .filter(|s| s.starts_with("{\"") && !s.contains('\n')),
    );
    assert!(
        blocks > 20 && examples.len() > blocks,
        "the examples are found"
    );
    let (mut requests, mut answers) = (0, 0);
    for e in examples {
        let v = json::parse(e).unwrap_or_else(|why| panic!("{why}: {e}"));
        if v.get("event").is_some() {
            continue;
        }
        if v.get("cmd").is_some() {
            is_request(&v).unwrap_or_else(|why| panic!("{e}\n{why}"));
            protocol::parse(e)
                .request
                .unwrap_or_else(|why| panic!("{e}\n{why}"));
            requests += 1;
        } else {
            is_answer(&v).unwrap_or_else(|why| panic!("{e}\n{why}"));
            answers += 1;
        }
    }
    assert!(requests >= 10 && answers >= 10, "{requests} {answers}");
}

#[test]
fn what_the_code_writes_fits() {
    let mut app = StandIn::default();
    app.focused = true;
    app.text = "hi".into();
    let plain = app.tree();
    app.secret = true;
    for line in [
        protocol::state(State::Waiting, None),
        protocol::state(State::Refused, Some("too many clients")),
        protocol::ping(Some(1), "my-app", "1.2.3", &["tree"], true),
        protocol::actions(None, &app.actions()),
        protocol::ok(Some(1), "\"ran\":true"),
        protocol::ok(Some(1), "\"ran\":[\"page.next\"]"),
        protocol::error(Some(1), "no"),
        protocol::app_state(None, "my-app.state/1", &app.state()),
        protocol::tree(Some(2), &plain),
        protocol::tree(Some(2), &app.tree()),
        protocol::screenshot_header(None, ImageFormat::Png, 2, 1, 1.5, 8),
        protocol::settled(Some(3), true, 0),
        protocol::settled(None, false, 5000),
    ] {
        let v = json::parse(line.trim_end()).unwrap();
        is_answer(&v).unwrap_or_else(|why| panic!("{line}\n{why}"));
    }
    for bad in [
        "{}",
        r#"{"ok":false}"#,
        r#"{"ok":true,"error":"no"}"#,
        r#"{"ok":true,"nodes":[{"role":"button"}]}"#,
        r#"{"state":"maybe","version":1}"#,
    ] {
        assert!(is_answer(&json::parse(bad).unwrap()).is_err(), "{bad}");
    }
}

#[test]
fn the_schema_and_the_parser_agree() {
    for good in [
        r#"{"cmd":"ping"}"#,
        r#"{"cmd":"run","action":"page.open","arg":2}"#,
        r#"{"cmd":"run","action":"page.next","arg":null}"#,
        r#"{"cmd":"clock","set":"1970-01-01T00:01:00Z"}"#,
        r#"{"cmd":"clock","advance_ms":316224000000}"#,
        r#"{"cmd":"settle"}"#,
        r#"{"cmd":"settle","timeout_ms":60000}"#,
        r#"{"cmd":"screenshot"}"#,
        r#"{"cmd":"release","x":1,"y":2,"button":"middle"}"#,
        r#"{"cmd":"press","x":-1000000,"y":2,"count":3}"#,
        r#"{"cmd":"scroll","x":1,"y":2,"dy":-3.5}"#,
        r#"{"cmd":"leave"}"#,
        r#"{"cmd":"key","key":"Backspace","mods":[]}"#,
        r#"{"cmd":"key","key":"b","mods":["ctrl"]}"#,
        r#"{"id":7,"cmd":"text","text":""}"#,
    ] {
        is_request(&json::parse(good).unwrap()).unwrap_or_else(|why| panic!("{good}\n{why}"));
        protocol::parse(good)
            .request
            .unwrap_or_else(|why| panic!("{good}\n{why}"));
    }
    for bad in [
        "{}",
        r#"{"cmd":"nope"}"#,
        r#"{"cmd":"ping","extra":1}"#,
        r#"{"cmd":"ping","x":1}"#,
        r#"{"id":-1,"cmd":"ping"}"#,
        r#"{"id":1.5,"cmd":"ping"}"#,
        r#"{"cmd":"run"}"#,
        r#"{"cmd":"run","action":"a","arg":-1}"#,
        r#"{"cmd":"clock"}"#,
        r#"{"cmd":"clock","set":60}"#,
        r#"{"cmd":"clock","set":"1970-01-01T00:01:00Z","advance_ms":1}"#,
        r#"{"cmd":"clock","advance_ms":316224000001}"#,
        r#"{"cmd":"settle","timeout_ms":60001}"#,
        r#"{"cmd":"settle","timeout_ms":-1}"#,
        r#"{"cmd":"settle","set":1}"#,
        r#"{"cmd":"click","x":1}"#,
        r#"{"cmd":"click","x":1000001,"y":1}"#,
        r#"{"cmd":"click","x":1,"y":1,"count":4}"#,
        r#"{"cmd":"release","x":1,"y":1,"count":2}"#,
        r#"{"cmd":"scroll","x":1,"y":1}"#,
        r#"{"cmd":"key","key":""}"#,
        r#"{"cmd":"key","key":"ab"}"#,
        r#"{"cmd":"key","key":"Hello"}"#,
        r#"{"cmd":"key","key":"a","mods":["super"]}"#,
        r#"{"cmd":"screenshot","format":"jpeg"}"#,
        r#"{"cmd":"text"}"#,
    ] {
        assert!(is_request(&json::parse(bad).unwrap()).is_err(), "{bad}");
        assert!(protocol::parse(bad).request.is_err(), "{bad}");
    }
}
