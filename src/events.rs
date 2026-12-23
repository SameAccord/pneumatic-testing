//! Page events a test answers or waits for: JavaScript dialogs (`alert`, `confirm`, `prompt`,
//! `beforeunload`) and windows the page opens (`window.open`, `target="_blank"` links, form
//! posts into a new window).
//!
//! Dialogs block the page until someone answers them, so the tab answers each one the moment
//! it opens, by its [`DialogPolicy`]: dismissed by default, like Playwright, except
//! `beforeunload`, which is accepted so leaving the page goes ahead. Every dialog is logged
//! with what was done ([`crate::Tab::dialogs`]).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::page::{
    DialogType, EventJavascriptDialogOpening, EventWindowOpen, HandleJavaScriptDialogParams,
};
use futures::StreamExt;
use serde::Serialize;
use tokio::task::JoinHandle;

use crate::observe::now;

const MAX_LOG: usize = 200;

/// How to answer a dialog.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DialogAnswer {
    /// `true` presses OK, `false` presses Cancel
    pub accept: bool,
    /// text typed into a `prompt` before OK (its default text when `None`)
    pub prompt_text: Option<String>,
}

impl DialogAnswer {
    pub fn accept() -> Self {
        Self {
            accept: true,
            prompt_text: None,
        }
    }
    pub fn accept_with(text: impl Into<String>) -> Self {
        Self {
            accept: true,
            prompt_text: Some(text.into()),
        }
    }
    pub fn dismiss() -> Self {
        Self::default()
    }
}

/// What the tab does with dialogs: answers queued for the next dialogs (used first, one each),
/// then a standing answer if one is set, then the default (dismiss; accept `beforeunload`).
#[derive(Debug, Clone, Default)]
pub struct DialogPolicy {
    pub next: VecDeque<DialogAnswer>,
    pub always: Option<DialogAnswer>,
}

impl DialogPolicy {
    /// The answer for a dialog of this type, taking a queued one if there is one.
    pub fn answer(&mut self, kind: &str) -> DialogAnswer {
        if let Some(a) = self.next.pop_front() {
            return a;
        }
        if let Some(a) = &self.always {
            return a.clone();
        }
        DialogAnswer {
            accept: kind == "beforeunload",
            prompt_text: None,
        }
    }
}

/// A dialog the page showed, and how it was answered.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DialogSeen {
    /// seconds since the Unix epoch
    pub time: f64,
    /// `alert`, `confirm`, `prompt` or `beforeunload`
    pub kind: String,
    pub message: String,
    /// the text a `prompt` starts with
    pub default_prompt: String,
    pub url: String,
    pub accepted: bool,
    /// what was typed into a `prompt`, when it was accepted with text
    pub prompt_text: Option<String>,
    /// set when the browser refused the answer (the dialog may still be open)
    pub error: Option<String>,
}

/// A window the page asked to open.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct WindowOpened {
    /// seconds since the Unix epoch
    pub time: f64,
    pub url: String,
    pub window_name: String,
    /// whether a click or key press started it (pop-up blockers allow only those)
    pub user_gesture: bool,
}

/// Dialog policy and logs shared between a [`crate::Tab`] and its listeners.
#[derive(Debug, Default)]
pub struct PageEvents {
    pub(crate) policy: Mutex<DialogPolicy>,
    pub(crate) dialogs: Mutex<Vec<DialogSeen>>,
    pub(crate) opened: Mutex<Vec<WindowOpened>>,
}

impl PageEvents {
    fn push_dialog(&self, d: DialogSeen) {
        if let Ok(mut g) = self.dialogs.lock() {
            if g.len() >= MAX_LOG {
                g.remove(0);
            }
            g.push(d);
        }
    }
    fn push_opened(&self, w: WindowOpened) {
        if let Ok(mut g) = self.opened.lock() {
            if g.len() >= MAX_LOG {
                g.remove(0);
            }
            g.push(w);
        }
    }
}

/// `alert`, `confirm`, `prompt`, `beforeunload`.
pub fn dialog_kind(t: &DialogType) -> &'static str {
    match t {
        DialogType::Alert => "alert",
        DialogType::Confirm => "confirm",
        DialogType::Prompt => "prompt",
        DialogType::Beforeunload => "beforeunload",
    }
}

pub(crate) async fn attach(page: &Page, ev: Arc<PageEvents>) -> Result<Vec<JoinHandle<()>>> {
    let mut tasks = Vec::new();

    let mut dialogs = page
        .event_listener::<EventJavascriptDialogOpening>()
        .await?;
    let e = ev.clone();
    let p = page.clone();
    tasks.push(tokio::spawn(async move {
        while let Some(d) = dialogs.next().await {
            let kind = dialog_kind(&d.r#type);
            let answer = e
                .policy
                .lock()
                .map(|mut g| g.answer(kind))
                .unwrap_or_default();
            let mut params = HandleJavaScriptDialogParams::new(answer.accept);
            let typed = if answer.accept && kind == "prompt" {
                answer.prompt_text.clone()
            } else {
                None
            };
            params.prompt_text = typed.clone();
            let error = p.execute(params).await.err().map(|x| x.to_string());
            e.push_dialog(DialogSeen {
                time: now(),
                kind: kind.to_string(),
                message: d.message.clone(),
                default_prompt: d.default_prompt.clone().unwrap_or_default(),
                url: d.url.clone(),
                accepted: answer.accept,
                prompt_text: typed,
                error,
            });
        }
    }));

    let mut opens = page.event_listener::<EventWindowOpen>().await?;
    let e = ev;
    tasks.push(tokio::spawn(async move {
        while let Some(w) = opens.next().await {
            e.push_opened(WindowOpened {
                time: now(),
                url: w.url.clone(),
                window_name: w.window_name.clone(),
                user_gesture: w.user_gesture,
            });
        }
    }));

    Ok(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialogs_are_dismissed_unless_told_otherwise() {
        let mut p = DialogPolicy::default();
        assert!(!p.answer("confirm").accept);
        assert!(!p.answer("prompt").accept);
        // leaving the page goes ahead
        assert!(p.answer("beforeunload").accept);
    }

    #[test]
    fn queued_answers_come_first_then_the_standing_one() {
        let mut p = DialogPolicy::default();
        p.next.push_back(DialogAnswer::accept_with("Ada"));
        p.always = Some(DialogAnswer::accept());
        assert_eq!(p.answer("prompt"), DialogAnswer::accept_with("Ada"));
        assert_eq!(p.answer("confirm"), DialogAnswer::accept());
        p.always = Some(DialogAnswer::dismiss());
        assert!(!p.answer("beforeunload").accept);
    }
}
