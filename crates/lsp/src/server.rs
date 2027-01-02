//! The LSP loop: requests and notifications over standard input and output, answered from an
//! [`Analysis`].
//!
//! - Documents are synchronised by their edits (incremental sync), applied in turn.
//! - The analysis runs on a thread of its own, so the thread reading the input never waits on
//!   it. That thread takes all the messages waiting at once and handles them in order, then
//!   publishes the problems of each file they changed once: a file edited many times while it
//!   worked is analysed only as it is now, not after each edit.
//! - After a change, the problems of the changed file's mod are published.

use moddil_cast::Fit;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use lsp_server::{Connection, Message, Notification, Request, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidChangeWatchedFiles, DidCloseTextDocument, DidOpenTextDocument,
    DidSaveTextDocument, Notification as _, PublishDiagnostics,
};
use lsp_types::request::{
    Completion as CompletionRequest, Formatting, GotoDefinition, HoverRequest, InlayHintRequest,
    Request as _,
};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionOptions, CompletionParams, CompletionResponse,
    Diagnostic, DiagnosticSeverity, GotoDefinitionParams, GotoDefinitionResponse, Hover,
    HoverContents, HoverParams, HoverProviderCapability, InlayHint, InlayHintKind, InlayHintLabel,
    InlayHintParams, Location, MarkupContent, MarkupKind, NumberOrString, OneOf, Position,
    PublishDiagnosticsParams, Range, ServerCapabilities, TextDocumentSyncCapability,
    TextDocumentSyncKind, Uri,
};

use crate::text::{LineIndex, path_uri, uri_path};
use crate::{Analysis, CompletionKind};

/// Runs the language server on standard input and output until the client shuts it down.
///
/// # Errors
///
/// A broken connection, or a client that does not speak the protocol.
pub fn run() -> Result<(), String> {
    let (conn, io) = Connection::stdio();
    serve(&conn)?;
    // The writer thread ends once its channel closes: the connection goes first.
    drop(conn);
    io.join().map_err(|e| e.to_string())
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Serves `conn` until it is shut down: [`run`]'s loop, on any connection (an in-memory one in
/// tests).
///
/// # Errors
///
/// A broken connection, or a client that does not speak the protocol.
pub fn serve(conn: &Connection) -> Result<(), String> {
    let caps = ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Kind(
            TextDocumentSyncKind::INCREMENTAL,
        )),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        document_formatting_provider: Some(OneOf::Left(true)),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(vec![".".to_string(), ":".to_string()]),
            ..CompletionOptions::default()
        }),
        ..ServerCapabilities::default()
    };
    conn.initialize(serde_json::to_value(caps).map_err(err)?)
        .map_err(err)?;
    let (jobs, inbox) = mpsc::channel::<Message>();
    let out = conn.sender.clone();
    let sender: Send = Box::new(move |m| out.send(m).map_err(err));
    std::thread::scope(|scope| {
        // The passes follow a program's nesting by calling themselves: on the stack the
        // compiler's own commands run on.
        let worker = std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn_scoped(scope, move || {
                let mut s = Server {
                    sender,
                    analysis: Analysis::new(),
                };
                s.work(&inbox)
            })
            .expect("a thread to analyse on");
        let read = (|| {
            for msg in &conn.receiver {
                if let Message::Request(req) = &msg
                    && conn.handle_shutdown(req).map_err(err)?
                {
                    return Ok(());
                }
                if jobs.send(msg).is_err() {
                    break;
                }
            }
            Ok(())
        })();
        // The worker ends once its inbox closes.
        drop(jobs);
        let worked = worker
            .join()
            .map_err(|_| "the analysis thread panicked".to_string())?;
        read.and(worked)
    })
}

/// How the analysis thread sends a message to the client.
type Send = Box<dyn Fn(Message) -> Result<(), String> + std::marker::Send>;

struct Server {
    sender: Send,
    analysis: Analysis,
}

fn path_of(uri: &Uri) -> Option<PathBuf> {
    uri_path(uri.as_str())
}

fn uri_of(path: &Path) -> Option<Uri> {
    path_uri(path).parse().ok()
}

impl Server {
    fn send(&self, m: impl Into<Message>) -> Result<(), String> {
        (self.sender)(m.into())
    }

    /// Handles what arrives in `inbox` until it closes: each time, every message waiting, in
    /// order, then the problems of the files they changed, each once.
    fn work(&mut self, inbox: &mpsc::Receiver<Message>) -> Result<(), String> {
        while let Ok(first) = inbox.recv() {
            let mut changed: Vec<PathBuf> = Vec::new();
            for msg in std::iter::once(first).chain(inbox.try_iter()) {
                match msg {
                    Message::Request(req) => {
                        // A request sees the problems of what changed before it.
                        for path in std::mem::take(&mut changed) {
                            self.publish_guarded(&path)?;
                        }
                        let id = req.id.clone();
                        match guarded(|| self.request(req)) {
                            Ok(sent) => sent?,
                            // The editor gets an answer, and the server goes on.
                            Err(why) => self.send(Response::new_err(
                                id,
                                lsp_server::ErrorCode::InternalError as i32,
                                format!("a bug in moddil: {why}"),
                            ))?,
                        }
                    }
                    Message::Notification(n) => match guarded(|| self.notification(n)) {
                        Ok(path) => {
                            if let Some(path) = path?
                                && !changed.contains(&path)
                            {
                                changed.push(path);
                            }
                        }
                        Err(why) => eprintln!("moddil lsp: a bug in moddil: {why}"),
                    },
                    Message::Response(_) => {}
                }
            }
            for path in changed {
                self.publish_guarded(&path)?;
            }
        }
        Ok(())
    }

    /// [`Server::publish`], which a panic in the analysis does not end the server by: the
    /// file's problems are then not sent this time.
    fn publish_guarded(&mut self, path: &Path) -> Result<(), String> {
        match guarded(|| self.publish(path)) {
            Ok(sent) => sent,
            Err(why) => {
                eprintln!("moddil lsp: a bug in moddil: {why}");
                Ok(())
            }
        }
    }

    /// Handles a notification; the file whose text it changed, if it did.
    fn notification(&mut self, n: Notification) -> Result<Option<PathBuf>, String> {
        match n.method.as_str() {
            DidOpenTextDocument::METHOD => {
                let p: lsp_types::DidOpenTextDocumentParams = from(n.params)?;
                if let Some(path) = path_of(&p.text_document.uri) {
                    self.analysis.set_text(&path, &p.text_document.text);
                    return Ok(Some(path));
                }
            }
            // Its edits, in turn, on the text as it is (incremental sync).
            DidChangeTextDocument::METHOD => {
                let p: lsp_types::DidChangeTextDocumentParams = from(n.params)?;
                if let Some(path) = path_of(&p.text_document.uri) {
                    let edits: Vec<_> = p
                        .content_changes
                        .into_iter()
                        .map(|c| {
                            let range = c.range.map(|r| {
                                (
                                    (r.start.line, r.start.character),
                                    (r.end.line, r.end.character),
                                )
                            });
                            (range, c.text)
                        })
                        .collect();
                    let old = self.analysis.text(&path).unwrap_or_default();
                    let text = crate::text::apply_edits(&old, &edits);
                    self.analysis.set_text(&path, &text);
                    return Ok(Some(path));
                }
            }
            DidCloseTextDocument::METHOD => {
                let p: lsp_types::DidCloseTextDocumentParams = from(n.params)?;
                let path = path_of(&p.text_document.uri);
                return Ok(path.filter(|path| self.analysis.close(path)));
            }
            DidSaveTextDocument::METHOD => {}
            // A manifest changed, or files came or went: read the programs again.
            DidChangeWatchedFiles::METHOD => self.analysis.reload(),
            _ => {}
        }
        Ok(None)
    }

    /// Publishes the problems of the mod `path` is in, file by file.
    fn publish(&mut self, path: &Path) -> Result<(), String> {
        for (file, problems) in self.analysis.problems(path) {
            let text = self.analysis.text(&file).unwrap_or_default();
            let ix = LineIndex::new(&text);
            let diagnostics = problems
                .into_iter()
                .map(|p| Diagnostic {
                    range: range(&ix, p.range.start, p.range.end),
                    severity: Some(if p.error {
                        DiagnosticSeverity::ERROR
                    } else {
                        DiagnosticSeverity::WARNING
                    }),
                    code: Some(NumberOrString::String(p.code)),
                    source: Some("moddil".to_string()),
                    message: p.message,
                    ..Diagnostic::default()
                })
                .collect();
            let Some(uri) = uri_of(&file) else { continue };
            let params = PublishDiagnosticsParams {
                uri,
                diagnostics,
                version: None,
            };
            self.send(Notification::new(
                PublishDiagnostics::METHOD.to_string(),
                params,
            ))?;
        }
        Ok(())
    }

    /// The file and byte offset of a position in a document.
    fn locate(&mut self, uri: &Uri, pos: Position) -> Option<(PathBuf, u32)> {
        let path = path_of(uri)?;
        let text = self.analysis.text(&path)?;
        let offset = LineIndex::new(&text).offset(pos.line, pos.character);
        Some((path, offset))
    }

    fn request(&mut self, req: Request) -> Result<(), String> {
        let id = req.id.clone();
        let result = match req.method.as_str() {
            HoverRequest::METHOD => {
                let p: HoverParams = from(req.params)?;
                let at = &p.text_document_position_params;
                let hover = self
                    .locate(&at.text_document.uri, at.position)
                    .and_then(|(path, offset)| self.analysis.hover(&path, offset))
                    .map(|value| Hover {
                        contents: HoverContents::Markup(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value,
                        }),
                        range: None,
                    });
                serde_json::to_value(hover)
            }
            GotoDefinition::METHOD => {
                let p: GotoDefinitionParams = from(req.params)?;
                let at = &p.text_document_position_params;
                let found = self
                    .locate(&at.text_document.uri, at.position)
                    .and_then(|(path, offset)| self.analysis.definition(&path, offset))
                    .and_then(|(file, r)| {
                        let text = self.analysis.text(&file)?;
                        let ix = LineIndex::new(&text);
                        Some(GotoDefinitionResponse::Scalar(Location {
                            uri: uri_of(&file)?,
                            range: range(&ix, r.start, r.end),
                        }))
                    });
                serde_json::to_value(found)
            }
            InlayHintRequest::METHOD => {
                let p: InlayHintParams = from(req.params)?;
                let hints = path_of(&p.text_document.uri).map(|path| {
                    let text = self.analysis.text(&path).unwrap_or_default();
                    let ix = LineIndex::new(&text);
                    self.analysis
                        .hints(&path)
                        .into_iter()
                        .map(|h| {
                            let (line, character) = ix.position(h.offset);
                            let (kind, left, right) = match h.kind {
                                crate::HintKind::Type => (Some(InlayHintKind::TYPE), false, false),
                                crate::HintKind::Parameter => {
                                    (Some(InlayHintKind::PARAMETER), false, true)
                                }
                                crate::HintKind::Effect => (None, true, false),
                            };
                            InlayHint {
                                position: Position { line, character },
                                label: InlayHintLabel::String(h.label),
                                kind,
                                text_edits: None,
                                tooltip: None,
                                padding_left: Some(left),
                                padding_right: Some(right),
                                data: None,
                            }
                        })
                        .collect::<Vec<_>>()
                });
                serde_json::to_value(hints)
            }
            // `moddil fmt`'s layout (`crates/fmt`): the whole document replaced, if it changes.
            // A file that does not parse is left as it is.
            Formatting::METHOD => {
                let p: lsp_types::DocumentFormattingParams = from(req.params)?;
                let edits = path_of(&p.text_document.uri).and_then(|path| {
                    let text = self.analysis.text(&path)?;
                    let formatted = moddil_fmt::format(&text).ok()?;
                    if formatted == text {
                        return Some(Vec::new());
                    }
                    let ix = LineIndex::new(&text);
                    Some(vec![lsp_types::TextEdit {
                        range: range(&ix, 0, text.len().fit::<u32>()),
                        new_text: formatted,
                    }])
                });
                serde_json::to_value(edits)
            }
            CompletionRequest::METHOD => {
                let p: CompletionParams = from(req.params)?;
                let at = &p.text_document_position;
                let items = self
                    .locate(&at.text_document.uri, at.position)
                    .map(|(path, offset)| self.analysis.complete(&path, offset))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|c| CompletionItem {
                        label: c.label,
                        kind: Some(kind(c.kind)),
                        detail: (!c.detail.is_empty()).then_some(c.detail),
                        ..CompletionItem::default()
                    })
                    .collect();
                serde_json::to_value(CompletionResponse::Array(items))
            }
            _ => {
                return self.send(Response::new_err(
                    id,
                    lsp_server::ErrorCode::MethodNotFound as i32,
                    format!("not supported: {}", req.method),
                ));
            }
        };
        self.send(Response::new_ok(id, result.map_err(err)?))
    }
}

fn from<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(err)
}

fn range(ix: &LineIndex<'_>, start: u32, end: u32) -> Range {
    let (l0, c0) = ix.position(start);
    let (l1, c1) = ix.position(end);
    Range {
        start: Position {
            line: l0,
            character: c0,
        },
        end: Position {
            line: l1,
            character: c1,
        },
    }
}

fn kind(k: CompletionKind) -> CompletionItemKind {
    match k {
        CompletionKind::Field => CompletionItemKind::FIELD,
        CompletionKind::Method => CompletionItemKind::METHOD,
        CompletionKind::Function => CompletionItemKind::FUNCTION,
        CompletionKind::Type => CompletionItemKind::STRUCT,
        CompletionKind::Variant => CompletionItemKind::ENUM_MEMBER,
        CompletionKind::Trait => CompletionItemKind::INTERFACE,
        CompletionKind::Module => CompletionItemKind::MODULE,
        CompletionKind::Local => CompletionItemKind::VARIABLE,
    }
}

/// What `f` gives, or the message of the panic it ended by: a panic in the analysis is a bug of
/// ours, and ends one request, not the server and the editor's session with it. (Rust has
/// printed it, on standard error, which the editor keeps.)
fn guarded<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|panic| {
        panic
            .downcast_ref::<&str>()
            .map(ToString::to_string)
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic".to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::guarded;

    #[test]
    fn a_panic_is_a_message_and_not_the_end() {
        assert_eq!(guarded(|| 3), Ok(3));
        assert_eq!(
            guarded(|| -> u8 { panic!("no such item") }),
            Err("no such item".to_string())
        );
        assert_eq!(
            guarded(|| -> u8 { panic!("item {}", 4) }),
            Err("item 4".to_string())
        );
    }
}
