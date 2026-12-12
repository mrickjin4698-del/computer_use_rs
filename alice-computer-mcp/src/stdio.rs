//! One UTF-8 JSON-RPC message per line. Keep malformed or oversized packets
//! isolated so their suffixes cannot become new requests.
use super::{json_rpc_error, JsonRpcRequest, McpServer};
use serde_json::{json, Value};
use std::io::{self, BufRead, Read, Write};

const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;

fn protocol_error(code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0", "id":null, "error":json_rpc_error(code, message)})
}

pub(super) fn invalid_request() -> Value {
    protocol_error(-32600, "invalid JSON-RPC request")
}

pub(super) fn serve(
    server: &McpServer,
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let size = input
            .by_ref()
            .take((MAX_REQUEST_BYTES + 1) as u64)
            .read_until(b'\n', &mut line)?;
        if size == 0 {
            return Ok(());
        }
        let response = if size > MAX_REQUEST_BYTES && !line.ends_with(b"\n") {
            // Drain to the delimiter without buffering the rest of the line.
            loop {
                line.clear();
                let n = input.by_ref().take(8192).read_until(b'\n', &mut line)?;
                if n == 0 || line.ends_with(b"\n") {
                    break;
                }
            }
            Some(protocol_error(-32600, "MCP request exceeds 4 MiB"))
        } else if line.iter().all(u8::is_ascii_whitespace) {
            None
        } else {
            match serde_json::from_slice::<JsonRpcRequest>(&line) {
                Ok(request) => server.handle(request),
                Err(error) if error.is_data() => Some(invalid_request()),
                Err(_) => Some(protocol_error(-32700, "invalid JSON")),
            }
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn responses(bytes: &[u8]) -> Vec<Value> {
        let server = McpServer::new(PathBuf::from("unused-mcp-test-sidecar"));
        let mut out = Vec::new();
        serve(&server, bytes, &mut out).unwrap();
        assert!(server.session.lock().unwrap().is_none());
        out.lines()
            .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
            .collect()
    }

    #[test]
    fn oversized_and_invalid_packets_do_not_desynchronize_stdio() {
        let mut bytes = vec![b'x'; MAX_REQUEST_BYTES + 1];
        bytes.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"ping\"}\n\xff\n");
        bytes.extend_from_slice(
            br#"{"jsonrpc":"1.0","id":1,"method":"ping"}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","method":"tools/call","params":{"name":"computer_health"}}
{"jsonrpc":"2.0","id":[],"method":"ping"}
{"jsonrpc":"2.0","id":"still-alive","method":"ping"}"#,
        );
        let replies = responses(&bytes);
        assert_eq!(replies.len(), 5);
        assert_eq!(replies[0]["error"]["code"], -32600);
        assert_eq!(replies[1]["error"]["code"], -32700);
        assert_eq!(replies[2]["error"]["code"], -32600);
        assert_eq!(replies[3]["error"]["code"], -32600);
        assert_eq!(replies[4]["id"], "still-alive");
    }

    #[test]
    fn negotiate_versions_and_separate_protocol_errors_from_tool_errors() {
        let mut bytes = Vec::new();
        for version in ["2024-11-05", "2025-06-18", "2025-11-25", "unrecognized"] {
            writeln!(
                bytes,
                "{}",
                json!({"jsonrpc":"2.0","id":version,"method":"initialize",
                "params":{"protocolVersion":version}})
            )
            .unwrap();
        }
        for params in [
            json!({}),
            json!({"name":"unknown"}),
            json!({"name":"computer_use","arguments":false}),
            json!({"name":"computer_use","execution_mode":"background_only","arguments":{"actions":[{"type":"wait","duration_ms":0}]}}),
            json!({"name":"computer_validate","arguments":{},"_meta":{"progressToken":2}}),
        ] {
            writeln!(
                bytes,
                "{}",
                json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":params})
            )
            .unwrap();
        }
        let replies = responses(&bytes);
        for reply in &replies[..3] {
            assert_eq!(reply["result"]["protocolVersion"], reply["id"]);
        }
        assert_eq!(replies[3]["result"]["protocolVersion"], "2025-11-25");
        for reply in &replies[4..8] {
            assert_eq!(reply["error"]["code"], -32602);
            assert!(reply["error"]["message"].is_string());
        }
        assert_eq!(replies[8]["result"]["isError"], true);
        assert_eq!(
            replies[8]["result"]["structuredContent"]["error"]["code"],
            "INVALID_ARGUMENTS"
        );
    }

    #[test]
    fn reject_misspelled_or_misplaced_action_controls_before_desktop_access() {
        let mut bytes = Vec::new();
        for arguments in [
            json!({"frame_id":"f","actions":[{"type":"click","x":0,"y":0}]}),
            json!({"execution_mod":"background_only","actions":[{"type":"wait"}]}),
            json!({"actions":[{"type":"click","capture_id":"c","x":0,"y":0}]}),
            json!({"actions":[{"type":"drag","path":[{"x":0,"y":0,"capture_id":"c"},[1,1]]}]}),
        ] {
            writeln!(
                bytes,
                "{}",
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"computer_use","arguments":arguments}})
            )
            .unwrap();
        }
        let replies = responses(&bytes);
        assert_eq!(replies.len(), 4);
        for reply in replies {
            assert_eq!(
                reply["result"]["structuredContent"]["error"]["code"],
                "INVALID_ARGUMENTS"
            );
        }
    }
}
