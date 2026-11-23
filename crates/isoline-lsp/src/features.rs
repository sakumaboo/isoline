//! The requests, each from the shared editing code.

use std::collections::HashMap;

use isoline_edit::complete::{self, Ctx, Kind};
use isoline_edit::literal::{self, Hex};
use isoline_edit::{graph, help, refactor};
use isoline_lang::ast::{File, StmtKind};
use isoline_lang::builtins;
use isoline_lang::lexer::{Tok, lex};
use isoline_lang::{Severity, Span};
use lsp_server::ErrorCode;
use lsp_types::{
    Color, ColorInformation, ColorPresentation, ColorPresentationParams, CompletionItem,
    CompletionItemKind, CompletionList, CompletionParams, CompletionResponse, CompletionTextEdit,
    Diagnostic, DiagnosticRelatedInformation, DiagnosticSeverity, DocumentColorParams,
    DocumentFormattingParams, DocumentSymbol, DocumentSymbolParams, DocumentSymbolResponse,
    Documentation, GotoDefinitionParams, GotoDefinitionResponse, Hover, HoverContents, HoverParams,
    InsertTextFormat, Location, MarkupContent, MarkupKind, NumberOrString, ParameterInformation,
    ParameterLabel, PrepareRenameResponse, PublishDiagnosticsParams, ReferenceParams, RenameParams,
    SignatureHelp, SignatureHelpParams, SignatureInformation, SymbolKind,
    TextDocumentPositionParams, TextEdit, Uri, WorkspaceEdit,
};

use crate::pos::Lines;
use crate::{Doc, Failure, Server};

fn failed(message: impl Into<String>) -> Failure {
    (ErrorCode::RequestFailed, message.into())
}

/// The document and byte offset of a position.
fn at<'s>(s: &'s Server, p: &TextDocumentPositionParams) -> Result<(&'s Doc, usize), Failure> {
    let doc = s.doc(&p.text_document.uri)?;
    let at = Lines::new(&doc.text).offset(p.position);
    Ok((doc, at))
}

// ---- diagnostics ----

/// The compiler's diagnostics of `doc`, to publish.
pub fn diagnostics(uri: &Uri, doc: &Doc) -> PublishDiagnosticsParams {
    let lines = Lines::new(&doc.text);
    let list = doc
        .compiled
        .diagnostics
        .iter()
        .map(|d| {
            let range = d
                .primary
                .as_ref()
                .map_or_else(Default::default, |l| lines.span(l.span));
            let mut message = d.message.clone();
            if let Some(l) = &d.primary
                && !l.message.is_empty()
                && l.message != d.message
            {
                message = format!("{message}\n{}", l.message);
            }
            for n in &d.notes {
                message.push_str(&format!("\nnote: {n}"));
            }
            let related: Vec<DiagnosticRelatedInformation> = d
                .secondary
                .iter()
                .map(|l| DiagnosticRelatedInformation {
                    location: Location::new(uri.clone(), lines.span(l.span)),
                    message: l.message.clone(),
                })
                .collect();
            Diagnostic {
                range,
                severity: Some(match d.severity {
                    Severity::Error => DiagnosticSeverity::ERROR,
                    Severity::Warning => DiagnosticSeverity::WARNING,
                    Severity::Note => DiagnosticSeverity::INFORMATION,
                }),
                code: Some(NumberOrString::String(d.code.to_string())),
                source: Some("isoline".into()),
                message,
                related_information: (!related.is_empty()).then_some(related),
                ..Diagnostic::default()
            }
        })
        .collect();
    PublishDiagnosticsParams::new(uri.clone(), list, None)
}

// ---- completion and signature help (#57) ----

fn item_kind(k: Kind) -> CompletionItemKind {
    match k {
        Kind::Argument | Kind::Attribute => CompletionItemKind::PROPERTY,
        Kind::Input | Kind::Parameter | Kind::Let => CompletionItemKind::VARIABLE,
        Kind::Param | Kind::Implicit => CompletionItemKind::CONSTANT,
        Kind::Block => CompletionItemKind::MODULE,
        Kind::Output => CompletionItemKind::FIELD,
        Kind::Fn | Kind::Builtin => CompletionItemKind::FUNCTION,
        Kind::Keyword => CompletionItemKind::KEYWORD,
    }
}

/// `text` with the snippet syntax escaped.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '$' | '}') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// An accepted entry's text as a snippet: its selection (the first
/// placeholder argument) is the first tab stop, else the cursor goes there.
fn snippet(ins: &complete::Insert) -> String {
    let t = &ins.text;
    let (a, b) = (ins.select.start.min(t.len()), ins.select.end.min(t.len()));
    if a == b {
        format!("{}$0{}", escape(&t[..a]), escape(&t[a..]))
    } else {
        format!(
            "{}${{1:{}}}{}",
            escape(&t[..a]),
            escape(&t[a..b]),
            escape(&t[b..])
        )
    }
}

pub fn completion(s: &Server, p: CompletionParams) -> Result<CompletionResponse, Failure> {
    let (doc, at) = at(s, &p.text_document_position)?;
    let text = &doc.text;
    let lines = Lines::new(text);
    let site = complete::site(text, at);
    let mut items = Vec::new();
    if site.ctx != Ctx::None {
        let (ttext, typed) = doc.typing();
        let cands = complete::rank(
            complete::candidates(&site, text, &doc.compiled.file, typed),
            site.prefix(text),
        );
        let g = graph::build(ttext, typed);
        for (i, c) in cands.iter().enumerate() {
            let ins = complete::insert(c, &site);
            let (new_text, format) = if s.snippets {
                (snippet(&ins), InsertTextFormat::SNIPPET)
            } else {
                (ins.text.clone(), InsertTextFormat::PLAIN_TEXT)
            };
            let detail = match (c.ty.is_empty(), c.kind) {
                (true, k) => k.label().to_string(),
                (false, k) => format!("{} · {}", c.ty, k.label()),
            };
            let doc_text = complete::tip(c, &g, &typed.file, ttext);
            items.push(CompletionItem {
                label: c.name.clone(),
                kind: Some(item_kind(c.kind)),
                detail: Some(detail),
                documentation: doc_text.map(|d| {
                    Documentation::MarkupContent(MarkupContent {
                        kind: MarkupKind::PlainText,
                        value: d,
                    })
                }),
                sort_text: Some(format!("{i:05}")),
                filter_text: Some(c.name.clone()),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(
                    lines.range(ins.range.clone()),
                    new_text,
                ))),
                insert_text_format: Some(format),
                ..CompletionItem::default()
            });
        }
    }
    Ok(CompletionResponse::List(CompletionList {
        // The list is filtered by the word typed: ask again as it grows.
        is_incomplete: true,
        items,
    }))
}

/// UTF-16 length.
fn units(s: &str) -> u32 {
    s.chars().map(char::len_utf16).sum::<usize>() as u32
}

pub fn signature_help(
    s: &Server,
    p: SignatureHelpParams,
) -> Result<Option<SignatureHelp>, Failure> {
    let (doc, at) = at(s, &p.text_document_position_params)?;
    let Some(call) = complete::site(&doc.text, at).call else {
        return Ok(None);
    };
    let lines = complete::hint(&call, &doc.compiled.file, &doc.text);
    if lines.is_empty() {
        return Ok(None);
    }
    let overloads = builtins::lookup(&call.name);
    let mut active = None;
    let signatures = lines
        .iter()
        .enumerate()
        .map(|(k, segs)| {
            let mut label = String::new();
            let mut params = Vec::new();
            let mut current = None;
            for (j, (seg, cur)) in segs.iter().enumerate() {
                let start = units(&label);
                label.push_str(seg);
                // The parameters are between the head (`fbm(`) and the
                // tail (`) -> float`), separated by `, `.
                if j > 0 && j + 1 < segs.len() && seg != ", " {
                    if *cur {
                        current = Some(params.len() as u32);
                    }
                    params.push(ParameterInformation {
                        label: ParameterLabel::LabelOffsets([start, units(&label)]),
                        documentation: None,
                    });
                }
            }
            if current.is_some() && active.is_none() {
                active = Some(k as u32);
            }
            SignatureInformation {
                label,
                documentation: overloads.get(k).map(|b| {
                    Documentation::MarkupContent(MarkupContent {
                        kind: MarkupKind::PlainText,
                        value: b.doc.to_string(),
                    })
                }),
                parameters: Some(params),
                active_parameter: current,
            }
        })
        .collect::<Vec<_>>();
    let active_parameter = active.and_then(|k| signatures[k as usize].active_parameter);
    Ok(Some(SignatureHelp {
        signatures,
        active_signature: Some(active.unwrap_or(0)),
        active_parameter,
    }))
}

// ---- hover and navigation (#40) ----

/// The identifier token at byte `at`.
fn ident_at(text: &str, at: usize) -> Option<Span> {
    lex(text)
        .tokens
        .into_iter()
        .find(|t| t.tok == Tok::Ident && t.span.start as usize <= at && at <= t.span.end as usize)
        .map(|t| t.span)
}

pub fn hover(s: &Server, p: HoverParams) -> Result<Option<Hover>, Failure> {
    let (doc, at) = at(s, &p.text_document_position_params)?;
    let g = graph::build(&doc.text, &doc.compiled);
    // `help::ident` wants the cursor inside the word; at its end, step back.
    let span = ident_at(&doc.text, at);
    let inside = span.map_or(at, |sp| at.min((sp.end as usize).saturating_sub(1)));
    let Some(tip) = help::ident(&g, &doc.compiled.file, &doc.text, inside) else {
        return Ok(None);
    };
    // The signature (its first line, or up to `) -> T` when it is written
    // one parameter per line) as code, the rest as text.
    let lines: Vec<&str> = tip.lines().collect();
    let head = match lines.first() {
        Some(l) if l.ends_with('(') => lines
            .iter()
            .position(|l| l.starts_with(')'))
            .map_or(1, |k| k + 1),
        _ => 1,
    };
    let first = lines[..head.min(lines.len())].join("\n");
    let rest = lines.get(head..).map_or(String::new(), |r| r.join("\n"));
    let mut value = format!("```isoline\n{first}\n```");
    if !rest.trim().is_empty() {
        // Keep the tip's line breaks.
        value.push_str("\n\n");
        value.push_str(&rest.replace('\n', "  \n"));
    }
    Ok(Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: span.map(|sp| Lines::new(&doc.text).span(sp)),
    }))
}

/// The top-level item named at byte `at`: its own name, or a reference to
/// it (`help::definition`).
fn symbol_at(file: &File, text: &str, at: usize) -> Option<usize> {
    file.stmts
        .iter()
        .position(|s| {
            s.kind != StmtKind::Set
                && !s.name.name.is_empty()
                && s.name.span.start as usize <= at
                && at <= s.name.span.end as usize
        })
        .or_else(|| help::definition(file, text, at))
}

pub fn definition(
    s: &Server,
    p: GotoDefinitionParams,
) -> Result<Option<GotoDefinitionResponse>, Failure> {
    let uri = p.text_document_position_params.text_document.uri.clone();
    let (doc, at) = at(s, &p.text_document_position_params)?;
    let file = &doc.compiled.file;
    Ok(symbol_at(file, &doc.text, at).map(|i| {
        let range = Lines::new(&doc.text).span(file.stmts[i].name.span);
        GotoDefinitionResponse::Scalar(Location::new(uri, range))
    }))
}

/// The calls of `fn` `name` (`name(…)`, `x.name`, `x |> name`), outside
/// attributes, by token.
fn fn_calls(file: &File, text: &str, name: &str) -> Vec<Span> {
    let toks = lex(text).tokens;
    let in_attr = |sp: Span| {
        file.stmts
            .iter()
            .flat_map(|s| s.attr_groups.iter())
            .any(|g| g.start <= sp.start && sp.end <= g.end)
    };
    toks.iter()
        .enumerate()
        .filter(|(k, t)| {
            t.tok == Tok::Ident
                && text.get(t.span.range()) == Some(name)
                && (toks.get(k + 1).is_some_and(|n| n.tok == Tok::LParen)
                    || k.checked_sub(1)
                        .is_some_and(|j| matches!(toks[j].tok, Tok::Dot | Tok::Pipe)))
                && !in_attr(t.span)
        })
        .map(|(_, t)| t.span)
        .collect()
}

/// Every reference to statement `i` (its definition not included).
fn references_of(file: &File, text: &str, i: usize) -> Vec<Span> {
    let s = &file.stmts[i];
    match s.kind {
        StmtKind::Fn => fn_calls(file, text, &s.name.name)
            .into_iter()
            .filter(|sp| *sp != s.name.span)
            .collect(),
        // An `out` is not referenced; a `set` has no name to refer to.
        StmtKind::Out | StmtKind::Set => Vec::new(),
        _ => refactor::refs(file, &s.name.name)
            .into_iter()
            .map(|r| r.name)
            .collect(),
    }
}

pub fn references(s: &Server, p: ReferenceParams) -> Result<Option<Vec<Location>>, Failure> {
    let uri = p.text_document_position.text_document.uri.clone();
    let (doc, at) = at(s, &p.text_document_position)?;
    let file = &doc.compiled.file;
    let Some(i) = symbol_at(file, &doc.text, at) else {
        return Ok(None);
    };
    let lines = Lines::new(&doc.text);
    let mut spans = Vec::new();
    if p.context.include_declaration {
        spans.push(file.stmts[i].name.span);
    }
    spans.extend(references_of(file, &doc.text, i));
    Ok(Some(
        spans
            .into_iter()
            .map(|sp| Location::new(uri.clone(), lines.span(sp)))
            .collect(),
    ))
}

// ---- rename (#17) ----

pub fn prepare_rename(
    s: &Server,
    p: TextDocumentPositionParams,
) -> Result<Option<PrepareRenameResponse>, Failure> {
    let (doc, at) = at(s, &p)?;
    let file = &doc.compiled.file;
    match symbol_at(file, &doc.text, at) {
        Some(i) => {
            let name = &file.stmts[i].name;
            Ok(Some(PrepareRenameResponse::RangeWithPlaceholder {
                range: Lines::new(&doc.text).span(name.span),
                placeholder: name.name.clone(),
            }))
        }
        None => Err(failed(
            "only a param, let, block, out or fn of this file can be renamed",
        )),
    }
}

/// One edit turning `old` into `new`: the changed middle, between their
/// common prefix and suffix.
pub fn diff(old: &str, new: &str) -> TextEdit {
    let mut a = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(x, y)| x == y)
        .count();
    while !old.is_char_boundary(a) || !new.is_char_boundary(a) {
        a -= 1;
    }
    let max = old.len().min(new.len()) - a;
    let mut b = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(max)
        .take_while(|(x, y)| x == y)
        .count();
    while !old.is_char_boundary(old.len() - b) || !new.is_char_boundary(new.len() - b) {
        b -= 1;
    }
    TextEdit::new(
        Lines::new(old).range(a..old.len() - b),
        new[a..new.len() - b].to_string(),
    )
}

/// Rename `fn` statement `i` to `new`: its name and every call, refused for
/// a name that is not free or when the compile gains errors.
fn rename_fn(doc: &Doc, i: usize, new: &str) -> Result<String, String> {
    use isoline_edit::palette::{KEYWORDS, RESERVED};
    let file = &doc.compiled.file;
    let s = &file.stmts[i];
    let valid = new
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && new.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let why = if !valid {
        Some("is not a valid name")
    } else if KEYWORDS.contains(&new) {
        Some("is a keyword")
    } else if RESERVED.contains(&new) {
        Some("is a builtin value")
    } else if !builtins::lookup(new).is_empty() {
        Some("is a builtin function")
    } else if file
        .stmts
        .iter()
        .any(|t| t.kind != StmtKind::Out && t.kind != StmtKind::Set && t.name.name == new)
    {
        Some("is already defined")
    } else {
        None
    };
    if let Some(why) = why {
        return Err(format!("can't rename to `{new}`: it {why}"));
    }
    let mut spans = vec![s.name.span];
    spans.extend(fn_calls(file, &doc.text, &s.name.name));
    spans.sort();
    spans.dedup();
    let mut out = doc.text.clone();
    for sp in spans.iter().rev() {
        out.replace_range(sp.range(), new);
    }
    let after = refactor::compile(&out);
    if after.error_count() > refactor::compile(&doc.text).error_count() {
        let first = after
            .diagnostics
            .iter()
            .find(|d| d.is_error())
            .map_or(String::new(), |d| d.message.clone());
        return Err(format!("can't rename to `{new}`: {first}"));
    }
    Ok(out)
}

pub fn rename(s: &Server, p: RenameParams) -> Result<Option<WorkspaceEdit>, Failure> {
    let uri = p.text_document_position.text_document.uri.clone();
    let (doc, at) = at(s, &p.text_document_position)?;
    let file = &doc.compiled.file;
    let Some(i) = symbol_at(file, &doc.text, at) else {
        return Err(failed("nothing to rename here"));
    };
    let new = if file.stmts[i].kind == StmtKind::Fn {
        rename_fn(doc, i, &p.new_name)
    } else {
        refactor::rename(&doc.text, &doc.compiled, i, &p.new_name)
    }
    .map_err(failed)?;
    let edit = diff(&doc.text, &new);
    Ok(Some(WorkspaceEdit::new(HashMap::from([(uri, vec![edit])]))))
}

// ---- formatting ----

pub fn formatting(
    s: &Server,
    p: DocumentFormattingParams,
) -> Result<Option<Vec<TextEdit>>, Failure> {
    let doc = s.doc(&p.text_document.uri)?;
    // A file that does not parse is left as it is (no error popup on
    // format-on-save); its diagnostics say why.
    Ok(match isoline_lang::fmt::format(&doc.text) {
        Ok(new) if new != doc.text => Some(vec![diff(&doc.text, &new)]),
        _ => Some(Vec::new()),
    })
}

// ---- colours (#50, #98) ----

pub fn document_color(
    s: &Server,
    p: DocumentColorParams,
) -> Result<Vec<ColorInformation>, Failure> {
    let doc = s.doc(&p.text_document.uri)?;
    let lines = Lines::new(&doc.text);
    Ok(literal::colours(&doc.text)
        .into_iter()
        .filter_map(|(span, hex)| {
            let [r, g, b, a] = hex?.rgba.map(|x| f32::from(x) / 255.0);
            Some(ColorInformation {
                range: lines.span(span),
                color: Color {
                    red: r,
                    green: g,
                    blue: b,
                    alpha: a,
                },
            })
        })
        .collect())
}

pub fn color_presentation(
    s: &Server,
    p: ColorPresentationParams,
) -> Result<Vec<ColorPresentation>, Failure> {
    let doc = s.doc(&p.text_document.uri)?;
    let bytes = Lines::new(&doc.text).bytes(p.range);
    let c = p.color;
    let rgba = [c.red, c.green, c.blue, c.alpha].map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8);
    // The colour as written there, in its own form (a literal, or the #98
    // call); a plain literal if the range holds neither.
    let was = doc.text.get(bytes).and_then(Hex::parse);
    let mut forms = Vec::new();
    if let Some(h) = was {
        forms.push(h.write(rgba));
    }
    if was.is_none_or(|h| h.call.is_some()) {
        let lit = Hex::parse_literal("#000000").expect("a literal");
        forms.push(lit.write(rgba));
    }
    Ok(forms
        .into_iter()
        .map(|label| ColorPresentation {
            text_edit: Some(TextEdit::new(p.range, label.clone())),
            label,
            additional_text_edits: None,
        })
        .collect())
}

// ---- document symbols ----

#[allow(deprecated)] // `DocumentSymbol::deprecated` must be written.
fn symbol(
    name: &str,
    detail: Option<String>,
    kind: SymbolKind,
    range: lsp_types::Range,
    selection: lsp_types::Range,
    children: Option<Vec<DocumentSymbol>>,
) -> DocumentSymbol {
    DocumentSymbol {
        name: name.to_string(),
        detail,
        kind,
        tags: None,
        deprecated: None,
        range,
        selection_range: selection,
        children,
    }
}

pub fn document_symbol(
    s: &Server,
    p: DocumentSymbolParams,
) -> Result<Option<DocumentSymbolResponse>, Failure> {
    let doc = s.doc(&p.text_document.uri)?;
    let c = &doc.compiled;
    let lines = Lines::new(&doc.text);
    let mut out = Vec::new();
    for (i, st) in c.file.stmts.iter().enumerate() {
        let name = &st.name.name;
        if name.is_empty() {
            continue;
        }
        let ty = match st.kind {
            StmtKind::Param => c.params.iter().find(|p| p.name == *name).map(|p| p.ty),
            StmtKind::Out => c.outputs.iter().find(|o| o.0 == *name).map(|o| o.1),
            _ => c.let_types.iter().find(|l| l.0 == i).map(|l| l.1),
        };
        let kw = st.kind.keyword();
        let mut detail = match ty {
            Some(t) => format!("{kw}: {t}"),
            None => kw.to_string(),
        };
        let kind = match st.kind {
            StmtKind::Param => SymbolKind::CONSTANT,
            StmtKind::Let | StmtKind::Pass => SymbolKind::VARIABLE,
            StmtKind::Out => SymbolKind::FIELD,
            StmtKind::Set => SymbolKind::PROPERTY,
            StmtKind::Block => SymbolKind::CLASS,
            StmtKind::Fn => SymbolKind::FUNCTION,
        };
        if let Some(f) = &st.func {
            detail = f.signature(name, &doc.text);
        }
        let children = st.block.as_ref().map(|b| {
            let port = |n: &isoline_lang::ast::Ident,
                        ty: &Option<isoline_lang::ast::Ident>,
                        what: &str,
                        span: Span| {
                let detail = match ty {
                    Some(t) => format!("{what}: {}", t.name),
                    None => what.to_string(),
                };
                symbol(
                    &n.name,
                    Some(detail),
                    SymbolKind::FIELD,
                    lines.span(span),
                    lines.span(n.span),
                    None,
                )
            };
            let mut v: Vec<DocumentSymbol> = b
                .inputs
                .iter()
                .map(|x| port(&x.name, &x.ty, "input", x.span))
                .collect();
            v.extend(
                b.outputs
                    .iter()
                    .map(|x| port(&x.name, &x.ty, "output", x.span)),
            );
            v
        });
        out.push(symbol(
            name,
            Some(detail),
            kind,
            lines.span(st.full_span()),
            lines.span(st.name.span),
            children,
        ));
    }
    Ok(Some(DocumentSymbolResponse::Nested(out)))
}
