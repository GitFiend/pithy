//! `pithy-lsp`: a language server for Pithy, which editors run and talk to
//! over standard input and output. It reports the compiler's errors as
//! files change, shows the type or declaration of a name, finds where a
//! name is declared and used, outlines a file, and formats one.

mod convert;
mod hover;
mod state;
mod std_files;
mod symbols;

use std::error::Error;
use std::process::Command;
use std::time::Duration;

use crossbeam_channel::RecvTimeoutError;
use lsp_server::{Connection, ExtractError, Message, Notification, Request, Response};
use lsp_types::notification::{
  DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument,
  Notification as _, PublishDiagnostics, ShowMessage,
};
use lsp_types::request::{
  DocumentSymbolRequest, Formatting, GotoDefinition, HoverRequest, References,
};
use lsp_types::{
  DocumentSymbolResponse, GotoDefinitionResponse, Hover, HoverContents, HoverProviderCapability,
  InitializeParams, MarkupContent, MarkupKind, MessageType, OneOf, PositionEncodingKind,
  PublishDiagnosticsParams, ServerCapabilities, ServerInfo, ShowMessageParams,
  TextDocumentSyncCapability, TextDocumentSyncKind, TextDocumentSyncOptions,
  TextDocumentSyncSaveOptions, TextEdit, Url,
};
use serde_json::Value;

use convert::Encoding;
use state::{State, path_of};

/// How long the editor must be quiet after a change before the package is
/// checked, so that typing is not checked one key at a time.
const SETTLE: Duration = Duration::from_millis(150);

fn main() -> Result<(), Box<dyn Error + Sync + Send>> {
  let (conn, io) = Connection::stdio();
  let (id, params) = conn.initialize_start()?;
  let params: InitializeParams = serde_json::from_value(params)?;
  // Bytes, as the compiler counts, when the editor can; else UTF-16.
  let utf8 = params
    .capabilities
    .general
    .and_then(|g| g.position_encodings)
    .is_some_and(|e| e.contains(&PositionEncodingKind::UTF8));
  let (enc, kind) = match utf8 {
    true => (Encoding::Utf8, PositionEncodingKind::UTF8),
    false => (Encoding::Utf16, PositionEncodingKind::UTF16),
  };
  let capabilities = ServerCapabilities {
    position_encoding: Some(kind),
    text_document_sync: Some(TextDocumentSyncCapability::Options(
      TextDocumentSyncOptions {
        open_close: Some(true),
        change: Some(TextDocumentSyncKind::FULL),
        save: Some(TextDocumentSyncSaveOptions::Supported(true)),
        ..TextDocumentSyncOptions::default()
      },
    )),
    hover_provider: Some(HoverProviderCapability::Simple(true)),
    definition_provider: Some(OneOf::Left(true)),
    references_provider: Some(OneOf::Left(true)),
    document_symbol_provider: Some(OneOf::Left(true)),
    document_formatting_provider: Some(OneOf::Left(true)),
    ..ServerCapabilities::default()
  };
  let result = serde_json::json!({
    "capabilities": capabilities,
    "serverInfo": ServerInfo {
      name: "pithy-lsp".to_string(),
      version: Some(pithy::VERSION.to_string()),
    },
  });
  conn.initialize_finish(id, result)?;
  if let Some(message) = compiler_mismatch() {
    let params = ShowMessageParams {
      typ: MessageType::WARNING,
      message,
    };
    let not = Notification::new(ShowMessage::METHOD.to_string(), params);
    conn.sender.send(Message::Notification(not))?;
  }
  run(&conn, State::new(enc))?;
  io.join()?;
  Ok(())
}

/// What to tell the user when the `pithy` on `PATH` was built from another
/// commit than this server's copy of the compiler, whose errors would then
/// not be the ones `pithy check` reports. Nothing when there is no `pithy`
/// to compare with.
fn compiler_mismatch() -> Option<String> {
  let out = Command::new("pithy").arg("--version").output().ok()?;
  let theirs = String::from_utf8_lossy(&out.stdout);
  let theirs = theirs
    .trim()
    .strip_prefix("pithy ")
    .filter(|_| out.status.success());
  if theirs == Some(pithy::VERSION) {
    return None;
  }
  // A `pithy` from before `--version` is older than this server.
  let theirs = theirs.unwrap_or("an older commit");
  Some(format!(
    "pithy-lsp was built from compiler {}, but `pithy` was built from {theirs}, so the errors \
     shown here may not be the ones `pithy check` reports. To install both from the same \
     commit, run `cargo install --path . && cargo install --path lsp` in the Pithy repository.",
    pithy::VERSION
  ))
}

fn run(conn: &Connection, mut state: State) -> Result<(), Box<dyn Error + Sync + Send>> {
  loop {
    let msg = if state.dirty.is_empty() {
      match conn.receiver.recv() {
        Ok(msg) => msg,
        Err(_) => return Ok(()),
      }
    } else {
      match conn.receiver.recv_timeout(SETTLE) {
        Ok(msg) => msg,
        Err(RecvTimeoutError::Timeout) => {
          publish(conn, &mut state);
          continue;
        }
        Err(RecvTimeoutError::Disconnected) => return Ok(()),
      }
    };
    match msg {
      Message::Request(req) => {
        if conn.handle_shutdown(&req)? {
          return Ok(());
        }
        // Answered from the files as they are now.
        publish(conn, &mut state);
        let id = req.id.clone();
        let resp = match handle(&mut state, req) {
          Ok(result) => Response::new_ok(id, result),
          Err((code, msg)) => Response::new_err(id, code, msg),
        };
        conn.sender.send(Message::Response(resp))?;
      }
      Message::Notification(not) => notify(&mut state, not),
      Message::Response(_) => {}
    }
  }
}

/// Checks the packages that changed and sends their diagnostics.
fn publish(conn: &Connection, state: &mut State) {
  for (uri, diagnostics) in state.check_dirty() {
    let params = PublishDiagnosticsParams {
      uri,
      diagnostics,
      version: None,
    };
    let not = Notification::new(PublishDiagnostics::METHOD.to_string(), params);
    let _ = conn.sender.send(Message::Notification(not));
  }
}

/// Notes a change to a file. Its package is checked once the editor is
/// quiet.
fn notify(state: &mut State, not: Notification) {
  let changed = |state: &mut State, uri: &Url, text: Option<String>| {
    let Some(path) = path_of(uri) else { return };
    // The standard library's files are only read: they are not a package
    // of the program.
    if path.extension().is_none_or(|e| e != "pithy") || std_files::name_of(&path).is_some() {
      return;
    }
    match text {
      Some(text) => state.docs.insert(path.clone(), text),
      None => state.docs.remove(&path),
    };
    if let Some(dir) = path.parent() {
      state.dirty.insert(dir.to_path_buf());
    }
  };
  let not = match cast_not::<DidOpenTextDocument>(not) {
    Ok(p) => return changed(state, &p.text_document.uri, Some(p.text_document.text)),
    Err(not) => not,
  };
  let not = match cast_not::<DidChangeTextDocument>(not) {
    // The whole text, as the server asks for.
    Ok(mut p) => {
      if let Some(change) = p.content_changes.pop() {
        changed(state, &p.text_document.uri, Some(change.text));
      }
      return;
    }
    Err(not) => not,
  };
  let not = match cast_not::<DidSaveTextDocument>(not) {
    Ok(p) => {
      let text = path_of(&p.text_document.uri).and_then(|path| state.docs.get(&path).cloned());
      return changed(state, &p.text_document.uri, text);
    }
    Err(not) => not,
  };
  if let Ok(p) = cast_not::<DidCloseTextDocument>(not) {
    // The file on disk counts again.
    changed(state, &p.text_document.uri, None);
  }
}

type Failed = (i32, String);

/// Answers a request.
fn handle(state: &mut State, req: Request) -> Result<Value, Failed> {
  let enc = state.enc;
  let req = match cast::<HoverRequest>(req) {
    Ok(p) => {
      let at = p.text_document_position_params;
      let hover = name_at(state, &at.text_document.uri, at.position, |a, u| Hover {
        contents: HoverContents::Markup(MarkupContent {
          kind: MarkupKind::Markdown,
          value: hover::hover(a, u),
        }),
        range: Some(hover::range_of(a, u.span, enc)),
      });
      return json(hover);
    }
    Err(req) => req?,
  };
  let req = match cast::<GotoDefinition>(req) {
    Ok(p) => {
      let at = p.text_document_position_params;
      let found = name_at(state, &at.text_document.uri, at.position, |a, u| {
        hover::definition(a, u, enc)
      });
      return json(found.flatten().map(GotoDefinitionResponse::Scalar));
    }
    Err(req) => req?,
  };
  let req = match cast::<References>(req) {
    Ok(p) => {
      let at = p.text_document_position;
      let with_decl = p.context.include_declaration;
      let found = name_at(state, &at.text_document.uri, at.position, |a, u| {
        hover::references(a, u, with_decl, enc)
      });
      return json(found);
    }
    Err(req) => req?,
  };
  let req = match cast::<DocumentSymbolRequest>(req) {
    Ok(p) => {
      let text = path_of(&p.text_document.uri).and_then(|path| state.text(&path));
      let found = text.map(|t| DocumentSymbolResponse::Nested(symbols::symbols(&t, enc)));
      return json(found);
    }
    Err(req) => req?,
  };
  let req = match cast::<Formatting>(req) {
    Ok(p) => {
      let Some(path) = path_of(&p.text_document.uri) else {
        return json(None::<Vec<TextEdit>>);
      };
      let Some(text) = state.text(&path) else {
        return json(None::<Vec<TextEdit>>);
      };
      let name = path.to_string_lossy().into_owned();
      // A file with a syntax error is left as it is; its diagnostics say why.
      let formatted = state
        .formatter()
        .map_err(|e| (lsp_server::ErrorCode::InternalError as i32, e))?
        .format(&name, &text);
      let edits = match formatted {
        Ok(new) if new != text => vec![TextEdit {
          range: convert::range(&text, 0, text.len() as u32, enc),
          new_text: new,
        }],
        _ => Vec::new(),
      };
      return json(edits);
    }
    Err(req) => req?,
  };
  Err((
    lsp_server::ErrorCode::MethodNotFound as i32,
    format!("pithy-lsp does not handle `{}`", req.method),
  ))
}

/// What `f` makes of the name at a position, if the file's package has
/// been analysed and there is a name there.
fn name_at<T>(
  state: &State,
  uri: &Url,
  pos: lsp_types::Position,
  f: impl FnOnce(&pithy::Analysis, &pithy::sema::NameUse) -> T,
) -> Option<T> {
  let path = path_of(uri)?;
  let (a, file) = state.analysis(&path)?;
  let u = hover::name_at(a, file, pos, state.enc)?;
  Some(f(a, u))
}

fn json(value: impl serde::Serialize) -> Result<Value, Failed> {
  serde_json::to_value(value)
    .map_err(|e| (lsp_server::ErrorCode::InternalError as i32, e.to_string()))
}

/// The request's parameters, if it is an `R`. Otherwise the request back,
/// or an error if it is an `R` whose parameters do not parse.
fn cast<R: lsp_types::request::Request>(
  req: Request,
) -> Result<R::Params, Result<Request, Failed>> {
  req.extract(R::METHOD).map(|(_, p)| p).map_err(|e| match e {
    ExtractError::MethodMismatch(req) => Ok(req),
    ExtractError::JsonError { method, error } => Err((
      lsp_server::ErrorCode::InvalidParams as i32,
      format!("bad parameters for `{method}`: {error}"),
    )),
  })
}

fn cast_not<N: lsp_types::notification::Notification>(
  not: Notification,
) -> Result<N::Params, Notification> {
  not.extract(N::METHOD).map_err(|e| match e {
    ExtractError::MethodMismatch(not) => not,
    // A notification cannot be answered, so one that does not parse is
    // dropped.
    ExtractError::JsonError { method, .. } => Notification::new(method, Value::Null),
  })
}
