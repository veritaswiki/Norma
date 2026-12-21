use std::io::{BufRead, BufReader, Write};
use std::sync::Arc;

use norma_core::{JsonValue, parse_json, to_json_string};
use norma_store::NormaStore;

use crate::MAX_REQUEST_BODY_BYTES;
use crate::embed_spi::EmbedSpiClient;
use crate::error::ServerError;
use crate::firewall::scrub_text_unified;
use crate::mcp_dispatch::{McpDispatcher, jsonrpc_error, non_empty_owned};

#[derive(Clone, Debug)]
pub struct StdioConfig {
    pub default_harness: String,
    pub default_agent: String,
    pub default_session: String,
}

impl Default for StdioConfig {
    fn default() -> Self {
        Self {
            default_harness: "mcp-stdio".into(),
            default_agent: "agent".into(),
            default_session: "default".into(),
        }
    }
}

pub fn run_stdio(store: Arc<NormaStore>, config: StdioConfig) -> Result<(), ServerError> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let reader = BufReader::new(stdin.lock());
    let writer = stdout.lock();
    run_stdio_io(store, config, reader, writer)
}

pub fn run_stdio_io<R: BufRead, W: Write>(
    store: Arc<NormaStore>,
    cfg: StdioConfig,
    reader: R,
    writer: W,
) -> Result<(), ServerError> {
    run_stdio_io_with_embed_spi(
        store,
        cfg,
        Arc::new(EmbedSpiClient::from_env()),
        reader,
        writer,
    )
}

pub fn run_stdio_io_with_embed_spi<R: BufRead, W: Write>(
    store: Arc<NormaStore>,
    cfg: StdioConfig,
    embed_spi: Arc<EmbedSpiClient>,
    mut reader: R,
    mut writer: W,
) -> Result<(), ServerError> {
    let disp = McpDispatcher::with_embed_spi(store, embed_spi);
    let mut harness = non_empty_owned(&cfg.default_harness, "mcp-stdio");
    let (agent, session) = (
        non_empty_owned(&cfg.default_agent, "agent"),
        non_empty_owned(&cfg.default_session, "default"),
    );
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let (n, over) = read_bounded_line(&mut reader, &mut buf, MAX_REQUEST_BODY_BYTES)?;
        if n == 0 {
            break;
        }
        let parsed = if over {
            Err((
                -32600,
                format!("request line exceeds maximum {MAX_REQUEST_BODY_BYTES} bytes"),
            ))
        } else {
            match std::str::from_utf8(&buf) {
                Err(_) => Err((-32700, "Parse error: request is not valid UTF-8".into())),
                Ok(s) if s.trim().is_empty() => continue,
                Ok(s) => parse_json(s.trim()).map_err(|e| (-32700, format!("Parse error: {e}"))),
            }
        };
        let req = match parsed {
            Ok(v) => v,
            Err((code, msg)) => {
                write_json_line(&mut writer, &jsonrpc_error(JsonValue::Null, code, &msg))?;
                continue;
            }
        };
        if let Some(name) = extract_initialize_client_name(&req) {
            harness = name;
        }
        if let Some(resp) = disp.handle_json_rpc(req, &harness, &agent, &session) {
            write_json_line(&mut writer, &resp)?;
        }
    }
    writer.flush()?;
    Ok(())
}

pub(crate) fn extract_initialize_client_name(raw: &JsonValue) -> Option<String> {
    (raw.get("method").and_then(JsonValue::as_str) == Some("initialize"))
        .then(|| {
            raw.pointer("/params/clientInfo/name")
                .and_then(JsonValue::as_str)
                .map(str::trim)
        })
        .flatten()
        .filter(|s| !s.is_empty())
        .map(|s| scrub_text_unified(s).into_owned())
}

fn write_json_line<W: Write>(w: &mut W, v: &JsonValue) -> Result<(), ServerError> {
    let mut enc = to_json_string(v).into_bytes();
    enc.push(b'\n');
    w.write_all(&enc)?;
    w.flush()?;
    Ok(())
}

fn read_bounded_line<R: BufRead>(
    r: &mut R,
    out: &mut Vec<u8>,
    max: usize,
) -> Result<(usize, bool), std::io::Error> {
    let (mut total, mut over) = (0usize, false);
    loop {
        let avail = r.fill_buf()?;
        if avail.is_empty() {
            return Ok((total, over));
        }
        let (take, nl) = avail
            .iter()
            .position(|&b| b == b'\n')
            .map_or((avail.len(), false), |i| (i + 1, true));
        if !over {
            if out.len().saturating_add(take) <= max {
                if let Some(slice) = avail.get(..take) {
                    out.extend_from_slice(slice);
                }
            } else {
                over = true;
                out.clear();
            }
        }
        total = total.saturating_add(take);
        r.consume(take);
        if nl {
            return Ok((total, over));
        }
    }
}
