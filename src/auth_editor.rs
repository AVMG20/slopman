//! Auth config editor shared by the request view and the folder view. OWNER: request agent.
use gpui::*;
use gpui_component::{
    Sizable as _,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use slopman_core::Auth;

use crate::widgets::{hint, mono, section_label, segmented};

pub enum AuthEditorEvent {
    Changed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Inherit,
    None,
    Bearer,
    Basic,
    ApiKey,
}

const KINDS: [Kind; 5] = [Kind::Inherit, Kind::None, Kind::Bearer, Kind::Basic, Kind::ApiKey];
const KIND_LABELS: [&str; 5] = ["Inherit", "None", "Bearer", "Basic", "API Key"];

pub struct AuthEditor {
    kind: Kind,
    token: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    api_key: Entity<InputState>,
    api_value: Entity<InputState>,
    api_in_query: bool,
    inherited_hint: SharedString,
    vars: Vec<crate::var_input::VarInput>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<AuthEditorEvent> for AuthEditor {}

impl AuthEditor {
    pub fn new(auth: &Auth, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |placeholder: &'static str, masked: bool, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).masked(masked))
        };
        let token = input("Token, e.g. {{token}}", false, window, cx);
        let username = input("Username", false, window, cx);
        let password = input("Password", true, window, cx);
        let api_key = input("Name, e.g. X-API-Key", false, window, cx);
        let api_value = input("Value, e.g. {{api_key}}", false, window, cx);
        let _subs = [&token, &username, &password, &api_key, &api_value]
            .into_iter()
            .map(|state| {
                cx.subscribe_in(state, window, |_, _, ev: &InputEvent, _, cx| {
                    if let InputEvent::Change = ev {
                        cx.emit(AuthEditorEvent::Changed);
                    }
                })
            })
            .collect();
        let mut this = Self {
            kind: Kind::Inherit,
            token,
            username,
            password,
            api_key,
            api_value,
            api_in_query: false,
            inherited_hint: "No auth".into(),
            vars: Vec::new(),
            _subs,
        };
        this.set_auth(auth, window, cx);
        this
    }

    /// Make the text fields variable-aware ({{var}} pills, autocomplete, hover).
    pub fn with_vars(mut self, scope: &crate::var_input::VarScope, window: &mut Window, cx: &mut Context<Self>) -> Self {
        for state in [&self.token, &self.username, &self.api_key, &self.api_value] {
            self.vars.push(crate::var_input::VarInput::attach(state, scope, window, cx));
        }
        self
    }

    /// Re-color variable pills after the scope changed.
    pub fn refresh_vars(&mut self, cx: &mut Context<Self>) {
        for var in &self.vars {
            var.refresh(cx);
        }
    }

    /// Load an auth config (does not emit `Changed`).
    pub fn set_auth(&mut self, auth: &Auth, window: &mut Window, cx: &mut Context<Self>) {
        let set = |state: &Entity<InputState>, v: &str, window: &mut Window, cx: &mut Context<Self>| {
            if state.read(cx).value().as_ref() != v {
                state.update(cx, |s, cx| s.set_value(v.to_string(), window, cx));
            }
        };
        self.kind = match auth {
            Auth::Inherit => Kind::Inherit,
            Auth::None => Kind::None,
            Auth::Bearer { token } => {
                set(&self.token, token, window, cx);
                Kind::Bearer
            }
            Auth::Basic { username, password } => {
                set(&self.username, username, window, cx);
                set(&self.password, password, window, cx);
                Kind::Basic
            }
            Auth::ApiKey { key, value, in_query } => {
                set(&self.api_key, key, window, cx);
                set(&self.api_value, value, window, cx);
                self.api_in_query = *in_query;
                Kind::ApiKey
            }
        };
        self.refresh_vars(cx);
        cx.notify();
    }

    pub fn auth(&self, cx: &App) -> Auth {
        let v = |s: &Entity<InputState>| s.read(cx).value().to_string();
        match self.kind {
            Kind::Inherit => Auth::Inherit,
            Kind::None => Auth::None,
            Kind::Bearer => Auth::Bearer { token: v(&self.token) },
            Kind::Basic => Auth::Basic { username: v(&self.username), password: v(&self.password) },
            Kind::ApiKey => Auth::ApiKey {
                key: v(&self.api_key),
                value: v(&self.api_value),
                in_query: self.api_in_query,
            },
        }
    }

    /// Short label for tab badges ("Bearer", "Basic", ...); None for Inherit/None.
    pub fn badge(&self) -> Option<&'static str> {
        match self.kind {
            Kind::Inherit | Kind::None => None,
            Kind::Bearer => Some("Bearer"),
            Kind::Basic => Some("Basic"),
            Kind::ApiKey => Some("API Key"),
        }
    }

    /// Text shown when the type is Inherit, e.g. "Inherited from folder Example: Bearer {{token}}".
    pub fn set_inherited_hint(&mut self, hint: impl Into<SharedString>, cx: &mut Context<Self>) {
        let hint = hint.into();
        if self.inherited_hint != hint {
            self.inherited_hint = hint;
            cx.notify();
        }
    }

    fn set_kind(&mut self, kind: Kind, cx: &mut Context<Self>) {
        if self.kind != kind {
            self.kind = kind;
            cx.emit(AuthEditorEvent::Changed);
            cx.notify();
        }
    }

    fn set_in_query(&mut self, in_query: bool, cx: &mut Context<Self>) {
        if self.api_in_query != in_query {
            self.api_in_query = in_query;
            cx.emit(AuthEditorEvent::Changed);
            cx.notify();
        }
    }
}

/// Human readable one-line description of an (effective) auth config.
pub fn describe_auth(auth: &Auth) -> String {
    match auth {
        Auth::Inherit | Auth::None => "No auth".into(),
        Auth::Bearer { token } => {
            if token.is_empty() {
                "Bearer (empty token)".into()
            } else if token.contains("{{") {
                format!("Bearer {}", shorten(token, 40))
            } else {
                "Bearer ••••••••".into()
            }
        }
        Auth::Basic { username, .. } => format!("Basic {}", shorten(username, 40)),
        Auth::ApiKey { key, in_query, .. } => {
            format!("API key {} in {}", shorten(key, 40), if *in_query { "query" } else { "header" })
        }
    }
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

fn field(label: &'static str, input: impl IntoElement, cx: &App) -> Div {
    v_flex().gap_1().w_full().max_w(px(520.)).child(section_label(label, cx)).child(input)
}

impl Render for AuthEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font = mono(cx);
        let selected = KINDS.iter().position(|k| *k == self.kind).unwrap_or(0);
        let entity = cx.entity().downgrade();
        let kind_picker = segmented(
            "auth-kind",
            &KIND_LABELS,
            selected,
            move |ix, _, cx| {
                entity.update(cx, |this, cx| this.set_kind(KINDS[ix], cx)).ok();
            },
            cx,
        );
        let vars = &self.vars;
        let mono_input = |state: &Entity<InputState>| -> AnyElement {
            let style = |input: Input| input.small().font_family(font.clone()).text_size(px(13.5));
            match vars.iter().find(|v| v.state() == state) {
                Some(var) => var.render(style).into_any_element(),
                None => style(Input::new(state)).into_any_element(),
            }
        };

        let body: AnyElement = match self.kind {
            Kind::Inherit => hint(self.inherited_hint.clone(), cx).into_any_element(),
            Kind::None => hint("No authentication is sent.", cx).into_any_element(),
            Kind::Bearer => field("Token", mono_input(&self.token), cx)
                .child(hint("Sent as Authorization: Bearer <token>", cx))
                .into_any_element(),
            Kind::Basic => v_flex()
                .gap_3()
                .child(field("Username", mono_input(&self.username), cx))
                .child(field("Password", Input::new(&self.password).small().font_family(font.clone()).text_size(px(13.5)).mask_toggle(), cx))
                .into_any_element(),
            Kind::ApiKey => {
                let entity = cx.entity().downgrade();
                v_flex()
                    .gap_3()
                    .child(field("Key", mono_input(&self.api_key), cx))
                    .child(field("Value", mono_input(&self.api_value), cx))
                    .child(
                        v_flex().gap_1().child(section_label("Add to", cx)).child(segmented(
                            "auth-api-in",
                            &["Header", "Query"],
                            self.api_in_query as usize,
                            move |ix, _, cx| {
                                entity.update(cx, |this, cx| this.set_in_query(ix == 1, cx)).ok();
                            },
                            cx,
                        )),
                    )
                    .into_any_element()
            }
        };

        v_flex().gap_3().w_full().child(div().flex().child(kind_picker)).child(body)
    }
}
