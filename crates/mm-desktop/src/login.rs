//! The sign-in screen.

use std::fmt;

use iced::widget::{button, column, container, text, text_input};
use iced::{Center, Element, Fill};
use mm_core::SessionState;

use crate::app::Message;

#[derive(Default, Clone)]
pub struct LoginForm {
    pub server: String,
    pub login_id: String,
    pub password: String,
    pub mfa: String,
}

/// Hand-written so the password and MFA code never show up in `Debug` output.
impl fmt::Debug for LoginForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginForm")
            .field("server", &self.server)
            .field("login_id", &self.login_id)
            .field("password", &"<redacted>")
            .field("mfa", &"<redacted>")
            .finish()
    }
}

pub fn view<'a>(form: &'a LoginForm, session: &'a SessionState) -> Element<'a, Message> {
    let logging_in = matches!(session, SessionState::LoggingIn);
    let mfa_needed = matches!(session, SessionState::MfaNeeded);

    let mut fields = column![text("Sign in to Mattermost").size(24)]
        .spacing(12)
        .max_width(360);

    if let SessionState::LoggedOut {
        notice: Some(notice),
    } = session
    {
        fields = fields.push(text(notice).style(text::danger));
    }
    if mfa_needed {
        fields = fields.push(text("Enter your multi-factor authentication code."));
    }

    fields = fields
        .push(
            text_input("Server URL", &form.server)
                .on_input(Message::LoginServer)
                .on_submit(Message::LoginSubmit),
        )
        .push(
            text_input("Username or email", &form.login_id)
                .on_input(Message::LoginUser)
                .on_submit(Message::LoginSubmit),
        )
        .push(
            text_input("Password", &form.password)
                .secure(true)
                .on_input(Message::LoginPassword)
                .on_submit(Message::LoginSubmit),
        );

    if mfa_needed {
        fields = fields.push(
            text_input("MFA code", &form.mfa)
                .on_input(Message::LoginMfa)
                .on_submit(Message::LoginSubmit),
        );
    }

    let label = if logging_in {
        "Signing in…"
    } else {
        "Sign in"
    };
    fields = fields.push(
        button(text(label))
            .width(Fill)
            .on_press_maybe((!logging_in).then_some(Message::LoginSubmit)),
    );

    container(fields)
        .center_x(Fill)
        .center_y(Fill)
        .align_x(Center)
        .into()
}
