//! Deterministic CDP responses over in-memory WebSocket frames. No network,
//! browser installation, wall-clock timeout or profile grants required.
use super::*;
use std::io::Cursor;
use tungstenite::protocol::Role;

pub(super) struct Script {
    incoming: Cursor<Vec<u8>>,
    end: io::ErrorKind,
    pub(super) sent: Vec<u8>,
}

impl Read for Script {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match self.incoming.read(bytes)? {
            0 => Err(self.end.into()),
            count => Ok(count),
        }
    }
}

fn socket(responses: &[Value], end: io::ErrorKind) -> Socket {
    let mut server = WebSocket::from_raw_socket(Cursor::new(Vec::new()), Role::Server, None);
    for response in responses {
        server
            .send(Message::Text(response.to_string().into()))
            .unwrap();
    }
    let stream = DeadlineStream {
        socket: Stream::Scripted(Script {
            incoming: Cursor::new(server.into_inner().into_inner()),
            end,
            sent: Vec::new(),
        }),
        deadline: Instant::now() + CALL_TIMEOUT,
    };
    WebSocket::from_raw_socket(stream, Role::Client, None)
}

fn sent(transport: &Transport) -> &[u8] {
    let connection = transport.connection.as_ref().unwrap();
    let Stream::Scripted(script) = &connection.socket.get_ref().socket else {
        unreachable!()
    };
    &script.sent
}

fn original() -> Endpoint {
    Endpoint {
        port: 9144,
        path: "/devtools/browser/00000000-0000-4000-8000-000000000001".into(),
    }
}

#[test]
fn loss_is_ambiguous_once_and_reconnect_never_replays_or_rediscovers() {
    use io::ErrorKind::{ConnectionReset, TimedOut};
    for (responses, end, expected) in [
        (vec![], ConnectionReset, "BROWSER_DISCONNECTED"),
        (vec![], TimedOut, "BROWSER_TIMEOUT"),
        (
            vec![json!({"id":9,"result":{}})],
            ConnectionReset,
            "BROWSER_PROTOCOL_ERROR",
        ),
    ] {
        let mut transport = Transport::new(original(), socket(&responses, end), None);
        let input = |t: &mut Transport| {
            t.call(
                Some("tab"),
                "Input.dispatchKeyEvent",
                json!({"type":"keyDown"}),
            )
            .unwrap_err()
        };
        let err = input(&mut transport);
        assert_eq!(err.code, expected);
        assert!(err.outcome_unknown);
        assert!(!transport.is_alive());
        assert!(transport.can_reconnect());
        let blocked = input(&mut transport);
        assert_eq!(blocked.code, "BROWSER_DISCONNECTED");
        assert!(!blocked.outcome_unknown);
        assert_eq!(transport.next_id, 2);
        let failure = transport
            .reconnect_with(|endpoint, _| {
                assert_eq!(endpoint.port, original().port);
                Err(Error::new("PRIVATE", &endpoint.path))
            })
            .unwrap_err();
        assert_eq!(failure.code, "BROWSER_RECONNECT_FAILED");
        assert!(!failure.message.contains(&original().path));
        assert!(transport.can_reconnect());
        transport
            .reconnect_with(|endpoint, _| {
                assert_eq!(endpoint.path, original().path);
                assert_eq!(endpoint.port, original().port);
                Ok(socket(
                    &[json!({"id":2,"result":{"targetInfos":[]}})],
                    ConnectionReset,
                ))
            })
            .unwrap();
        assert!(transport.is_alive());
        assert!(sent(&transport).is_empty());
        let result = transport
            .call(None, "Target.getTargets", json!({}))
            .unwrap();
        assert_eq!(result, json!({"targetInfos":[]}));
    }
}

#[test]
fn healthy_reconnect_preserves_current_session_on_failure_and_guards_open_dialogs() {
    use io::ErrorKind::ConnectionReset;
    let replies = [
        json!({"sessionId":"a","method":"Page.javascriptDialogOpening","params":{"type":"alert","message":"hold"}}),
        json!({"sessionId":"a","id":2,"result":{}}),
    ];
    let mut t = Transport::new(original(), socket(&replies, ConnectionReset), None);
    t.reconnect_with(|_, _| Err(launch_failed())).unwrap_err();
    assert!(t.is_alive());
    assert!(sent(&t).is_empty());
    let err = t
        .call(Some("a"), "DOM.describeNode", json!({}))
        .unwrap_err();
    assert_eq!(err.code, dialog::OPEN);
    let current = t.dialog("a").unwrap();
    let blocked = t
        .reconnect_with(|_, _| panic!("must not dial"))
        .unwrap_err();
    assert_eq!(blocked.code, dialog::OPEN);
    t.handle_dialog("a", &current.dialog_id, true, None)
        .unwrap();
    // No late replies from the old session can be accepted on a new socket.
    t.reconnect_with(|_, _| {
        Ok(socket(
            &[
                json!({"sessionId":"a","id":1,"result":{}}),
                json!({"id":3,"result":{}}),
            ],
            ConnectionReset,
        ))
    })
    .unwrap();
    assert_eq!(
        t.call(None, "Target.getTargets", json!({}))
            .unwrap_err()
            .code,
        "BROWSER_PROTOCOL_ERROR"
    );
}

#[cfg(unix)]
#[test]
fn owned_process_and_lock_survive_loss_but_not_an_unconfirmed_download_reset() {
    use io::ErrorKind::ConnectionReset;
    let root = Profile::temporary().unwrap();
    let named = || Profile::named_at(root.path(), "test");
    for grant_acknowledged in [false, true] {
        // A harmless child blocked on the parent's pipe represents Chromium.
        let process = BrowserProcess {
            child: Command::new("/bin/cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
            profile: named().unwrap(),
        };
        let mut t = Transport::new(original(), socket(&[], ConnectionReset), Some(process));
        t.call(None, "Target.getTargets", json!({})).unwrap_err();
        assert!(t.can_reconnect());
        assert_eq!(named().err().unwrap().code, "BROWSER_PROFILE_BUSY");
        let mut replies = vec![
            json!({"id":2,"result":{}}),
            json!({"id":3,"sessionId":"a","result":{"frameTree":{"frame":{"id":"frame"}}}}),
        ];
        if grant_acknowledged {
            replies.push(json!({"id":4,"result":{}}));
            replies.push(json!({"id":5,"error":{"code":-32000}}));
        }
        t.reconnect_with(|_, _| Ok(socket(&replies, ConnectionReset)))
            .unwrap();
        let mut wire =
            WebSocket::from_raw_socket(Cursor::new(sent(&t).to_vec()), Role::Server, None);
        let command: Value = serde_json::from_str(wire.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(command["method"], "Browser.setDownloadBehavior");
        assert_eq!(command["params"]["behavior"], "deny");
        assert_eq!(named().err().unwrap().code, "BROWSER_PROFILE_BUSY");
        let mut clicked = false;
        let result = t.download(
            "a",
            "https://fixture.test".into(),
            tempfile::tempdir().unwrap(),
            |_| {
                clicked = true;
                Err(launch_failed())
            },
        );
        assert!(result.is_err());
        assert_eq!(clicked, grant_acknowledged);
        assert!(!t.is_alive());
        assert!(!t.can_reconnect());
        assert!(named().is_ok());
    }
}
