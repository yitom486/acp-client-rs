use std::path::Path;

use acp_client::{
    Capabilities, Error, Method, OpenMode, open_session,
    ports::{Request, SessionBackend},
};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct Case {
    policy: String,
    caps: Vec<String>,
    fault: Option<String>,
    calls: Vec<String>,
    result: Option<Expected>,
}

#[derive(Debug, PartialEq, Deserialize)]
struct Expected {
    id: String,
    method: String,
}

#[derive(Default)]
struct Scripted<'a> {
    caps: Capabilities,
    fault: Option<&'a str>,
    calls: Vec<&'static str>,
}

impl SessionBackend for Scripted<'_> {
    fn capabilities(&self) -> Capabilities {
        self.caps
    }

    async fn execute(&mut self, cwd: &Path, request: Request<'_>) -> Result<String, Error> {
        assert_eq!(cwd, std::env::current_dir().unwrap());
        self.calls.push(match request {
            Request::New => "session/new",
            Request::Resume("existing") => "session/resume",
            Request::Load("existing") => "session/load",
            other => panic!("unexpected request {other:?}"),
        });
        match (request, self.fault) {
            (_, Some("uncertain")) => Err(Error::Rpc(-32603)),
            (_, Some("cancelled")) => Err(Error::Cancelled),
            (Request::New, Some("empty")) => Ok(" ".into()),
            (Request::New, _) => Ok("created".into()),
            (Request::Resume(_), Some("method")) => Err(Error::MethodNotFound),
            (Request::Resume(_), Some("missing")) => Err(Error::ResourceNotFound),
            (Request::Resume(_), Some("auth")) => Err(Error::AuthenticationRequired),
            (Request::Resume(_), Some("different-id")) => Ok("other".into()),
            (Request::Load(_), _) | (Request::Resume(_), None) => Ok("existing".into()),
            (_, Some(other)) => panic!("unknown fault {other}"),
        }
    }
}

#[tokio::test]
async fn matches_typescript_0_4_11_call_order_and_results() {
    let cwd = std::env::current_dir().unwrap();
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("fixtures/session-open.json")).unwrap();
    assert_eq!(cases.len(), 10);
    for case in &cases {
        let mode = match case.policy.as_str() {
            "new" => OpenMode::New,
            "restore-only" => OpenMode::RestoreOnly("existing"),
            "restore-or-create" => OpenMode::RestoreOrCreate("existing"),
            _ => panic!("unknown case: {case:?}"),
        };
        let mut backend = Scripted {
            caps: Capabilities {
                resume: case.caps.iter().any(|c| c == "resume"),
                load: case.caps.iter().any(|c| c == "load"),
            },
            fault: case.fault.as_deref(),
            calls: vec![],
        };
        let result = open_session(&mut backend, &cwd, mode).await;
        assert_eq!(backend.calls, case.calls, "{case:?}");
        if case.result.is_none() {
            let expected = match case.fault.as_deref() {
                Some("auth") => Error::AuthenticationRequired,
                Some("different-id") => Error::SessionMismatch,
                Some("missing") => Error::ResourceNotFound,
                _ => Error::RestoreUnsupported,
            };
            assert_eq!(result, Err(expected), "{case:?}");
        }
        let actual = result.ok().map(|s| Expected {
            id: s.id,
            method: match s.method {
                Method::New => "new",
                Method::Resume => "resume",
                Method::Load => "load",
            }
            .to_string(),
        });
        assert_eq!(actual, case.result, "{case:?}");
    }
}

#[tokio::test]
async fn invalid_input_never_reaches_the_agent() {
    let mut backend = Scripted::default();
    assert_eq!(
        open_session(&mut backend, Path::new("relative"), OpenMode::New).await,
        Err(Error::RelativeDirectory)
    );
    let cwd = std::env::current_dir().unwrap();
    for mode in [OpenMode::RestoreOnly(" "), OpenMode::RestoreOrCreate("")] {
        assert_eq!(
            open_session(&mut backend, &cwd, mode).await,
            Err(Error::EmptySessionId)
        );
    }
    assert!(backend.calls.is_empty());
}

#[tokio::test]
async fn no_fallback_after_cancellation_uncertain_delivery_or_id_mismatch() {
    let cwd = std::env::current_dir().unwrap();
    for (fault, expected) in [
        ("cancelled", Error::Cancelled),
        ("uncertain", Error::Rpc(-32603)),
        ("different-id", Error::SessionMismatch),
    ] {
        let mut backend = Scripted {
            caps: Capabilities {
                resume: true,
                load: true,
            },
            fault: Some(fault),
            calls: vec![],
        };
        assert_eq!(
            open_session(&mut backend, &cwd, OpenMode::RestoreOrCreate("existing")).await,
            Err(expected)
        );
        assert_eq!(backend.calls, ["session/resume"]);
    }
}

#[tokio::test]
async fn creation_is_never_repeated() {
    let cwd = std::env::current_dir().unwrap();
    for (fault, expected) in [
        ("uncertain", Error::Rpc(-32603)),
        ("empty", Error::EmptySessionId),
    ] {
        let mut backend = Scripted {
            fault: Some(fault),
            ..Default::default()
        };
        assert_eq!(
            open_session(&mut backend, &cwd, OpenMode::New).await,
            Err(expected)
        );
        assert_eq!(backend.calls, ["session/new"]);
    }
}
