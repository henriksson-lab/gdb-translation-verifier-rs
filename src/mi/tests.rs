use super::parser::parse_line;
use super::record::{AsyncKind, Record, ResultClass, StreamKind, Value};

#[test]
fn prompt() {
    assert_eq!(parse_line("(gdb)").unwrap(), Record::Prompt);
    assert_eq!(parse_line("(gdb) ").unwrap(), Record::Prompt);
}

#[test]
fn simple_done() {
    let r = parse_line("^done").unwrap();
    match r {
        Record::Result {
            token,
            class,
            payload,
        } => {
            assert_eq!(token, None);
            assert_eq!(class, ResultClass::Done);
            assert!(payload.is_empty());
        }
        _ => panic!("expected result"),
    }
}

#[test]
fn tokened_running() {
    let r = parse_line("42^running").unwrap();
    match r {
        Record::Result { token, class, .. } => {
            assert_eq!(token, Some(42));
            assert_eq!(class, ResultClass::Running);
        }
        _ => panic!(),
    }
}

#[test]
fn result_with_tuple() {
    let line = r#"^done,bkpt={number="1",type="breakpoint",func="main",line="10"}"#;
    let r = parse_line(line).unwrap();
    if let Record::Result { payload, .. } = r {
        let bkpt = &payload["bkpt"];
        if let Value::Tuple(t) = bkpt {
            assert_eq!(t["number"].as_str(), Some("1"));
            assert_eq!(t["func"].as_str(), Some("main"));
        } else {
            panic!("expected tuple");
        }
    } else {
        panic!();
    }
}

#[test]
fn exec_stopped_with_frame() {
    let line = r#"*stopped,reason="breakpoint-hit",bkptno="1",frame={func="main",file="t.c",line="10",args=[{name="argc",value="1"}]}"#;
    let r = parse_line(line).unwrap();
    if let Record::Async {
        kind,
        class,
        payload,
        ..
    } = r
    {
        assert_eq!(kind, AsyncKind::Exec);
        assert_eq!(class, "stopped");
        assert_eq!(payload["reason"].as_str(), Some("breakpoint-hit"));
        if let Value::Tuple(frame) = &payload["frame"] {
            assert_eq!(frame["func"].as_str(), Some("main"));
            if let Value::ValueList(args) = &frame["args"] {
                assert_eq!(args.len(), 1);
                if let Value::Tuple(a) = &args[0] {
                    assert_eq!(a["name"].as_str(), Some("argc"));
                } else {
                    panic!();
                }
            } else {
                panic!("expected value-list for args");
            }
        } else {
            panic!();
        }
    } else {
        panic!();
    }
}

#[test]
fn stack_list_frames_result_list() {
    // -stack-list-frames returns a list of result-elements named `frame`.
    let line = r#"^done,stack=[frame={level="0",func="a"},frame={level="1",func="b"}]"#;
    let r = parse_line(line).unwrap();
    if let Record::Result { payload, .. } = r {
        if let Value::ResultList(items) = &payload["stack"] {
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].0, "frame");
            assert_eq!(items[1].0, "frame");
        } else {
            panic!("expected result list");
        }
    } else {
        panic!();
    }
}

#[test]
fn console_stream() {
    let r = parse_line(r#"~"hello\n""#).unwrap();
    if let Record::Stream { kind, text } = r {
        assert_eq!(kind, StreamKind::Console);
        assert_eq!(text, "hello\n");
    } else {
        panic!();
    }
}

#[test]
fn log_stream_with_quotes() {
    let r = parse_line(r#"&"warning: \"foo\"""#).unwrap();
    if let Record::Stream { kind, text } = r {
        assert_eq!(kind, StreamKind::Log);
        assert_eq!(text, r#"warning: "foo""#);
    } else {
        panic!();
    }
}

#[test]
fn empty_list() {
    let r = parse_line(r#"^done,foo=[]"#).unwrap();
    if let Record::Result { payload, .. } = r {
        if let Value::ValueList(v) = &payload["foo"] {
            assert!(v.is_empty());
        } else {
            panic!();
        }
    } else {
        panic!();
    }
}

#[test]
fn error_class() {
    let r = parse_line(r#"^error,msg="No symbol \"foo\" in current context.""#).unwrap();
    if let Record::Result { class, payload, .. } = r {
        assert_eq!(class, ResultClass::Error);
        assert_eq!(
            payload["msg"].as_str(),
            Some(r#"No symbol "foo" in current context."#)
        );
    } else {
        panic!();
    }
}

#[test]
fn notify_async() {
    let r = parse_line(r#"=thread-created,id="1",group-id="i1""#).unwrap();
    if let Record::Async { kind, class, .. } = r {
        assert_eq!(kind, AsyncKind::Notify);
        assert_eq!(class, "thread-created");
    } else {
        panic!();
    }
}
