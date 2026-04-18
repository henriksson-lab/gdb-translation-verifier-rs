use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    Result {
        token: Option<u32>,
        class: ResultClass,
        payload: BTreeMap<String, Value>,
    },
    Async {
        token: Option<u32>,
        kind: AsyncKind,
        class: String,
        payload: BTreeMap<String, Value>,
    },
    Stream {
        kind: StreamKind,
        text: String,
    },
    Prompt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultClass {
    Done,
    Running,
    Connected,
    Error,
    Exit,
}

impl ResultClass {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "done" => ResultClass::Done,
            "running" => ResultClass::Running,
            "connected" => ResultClass::Connected,
            "error" => ResultClass::Error,
            "exit" => ResultClass::Exit,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsyncKind {
    Exec,   // *
    Status, // +
    Notify, // =
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Console, // ~
    Target,  // @
    Log,     // &
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Const(String),
    Tuple(BTreeMap<String, Value>),
    /// MI lists are either a sequence of bare values or a sequence of
    /// `name=value` results; we keep both shapes explicitly.
    ValueList(Vec<Value>),
    ResultList(Vec<(String, Value)>),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        if let Value::Const(s) = self {
            Some(s)
        } else {
            None
        }
    }
}
