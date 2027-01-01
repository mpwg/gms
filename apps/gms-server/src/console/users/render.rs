// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{Browser, USERS, view::escape};
use gms_store::{
    accounts::Role,
    administration::{Detail, User},
};
use std::fmt::Write;

fn status(user: &User) -> &'static str {
    if !user.enabled {
        "Disabled"
    } else if user.has_password {
        "Active"
    } else if user.invitation_expires.is_some() {
        "Invited"
    } else {
        "Awaiting password"
    }
}

pub(super) fn list(browser: &Browser, users: &[User]) -> String {
    let mut out = String::from(r#"<div class="columns"><section><h2>Accounts</h2><ul>"#);
    for user in users {
        let role = if user.role == Role::Admin {
            "Administrator"
        } else {
            "User"
        };
        write!(out,r#"<li><div><a href="{USERS}/{}">{}</a><small>{role}</small></div><span>{}</span></li>"#,user.id,escape(&user.username),status(user)).unwrap();
    }
    write!(out,r#"</ul></section><section><h2>New account</h2>{}
        <label>Username<input name="username" autocomplete="off" required></label>
        <button>Create user</button></form>
        <p>New users start without access. Choose an invitation or set a password on the next page.</p>
        </section></div>"#,browser.start_form("/admin/users/new")).unwrap();
    out
}

pub(super) fn detail(browser: &Browser, path: &str, data: &Detail) -> String {
    let user = &data.user;
    let mut out = format!(
        r#"<a href="{USERS}">All accounts</a><h2 class="name">{} <small>{}</small></h2>
        <div class="columns"><div>"#,
        escape(&user.username),
        status(user)
    );
    access(&mut out, browser, path, data);
    devices(&mut out, browser, path, data);
    out.push_str("</div><div>");
    if user.enabled {
        credentials(&mut out, browser, path, user);
    }
    preferences(&mut out, browser, path, data);
    out.push_str("</div></div>");
    out
}

fn access(out: &mut String, browser: &Browser, path: &str, data: &Detail) {
    let admin = data.user.role == Role::Admin;
    out.push_str("<section><h2>Access</h2>");
    if data.user.id == browser.session.user_id {
        out.push_str("<p>Administrator · Your account</p>");
    } else {
        let selected = |yes| if yes { " selected" } else { "" };
        write!(out,r#"{}<label>Role<select name="role"><option value="user"{}>User</option><option value="admin"{}>Administrator</option></select></label>
            <button>Save role</button></form>"#,browser.start_form(&format!("{path}/role")),selected(!admin),selected(admin)).unwrap();
    }
    out.push_str("<h3>Libraries</h3>");
    if admin {
        out.push_str("<p>Administrators have access to every library.</p>");
    } else if data.libraries.is_empty() {
        out.push_str("<p>No libraries configured.</p>");
    } else {
        out.push_str("<ul>");
        for library in &data.libraries {
            let granted = data.grants.contains(&library.id);
            let name = escape(&library.name);
            let (label, action) = if granted {
                ("Shared", "Remove access")
            } else {
                ("Private", "Grant access")
            };
            let form = browser.start_form(&format!("{path}/libraries/{}", library.id));
            write!(out,r#"<li><div>{name}<small>{label}</small></div>{form}<input type="hidden" name="granted" value="{}"><button class="quiet" aria-label="{action} for {name}">{action}</button></form></li>"#,!granted).unwrap();
        }
        out.push_str("</ul>");
    }
    out.push_str("</section>");
}

fn devices(out: &mut String, browser: &Browser, path: &str, data: &Detail) {
    out.push_str("<section><h2>Signed-in devices</h2>");
    if data.devices.is_empty() {
        out.push_str("<p>No active sessions.</p>");
    } else {
        out.push_str("<ul>");
        for device in &data.devices {
            let name = escape(&device.name);
            let channel = if device.session_id == browser.session.id {
                "This browser"
            } else if device.admin_browser {
                "Browser"
            } else {
                "Client"
            };
            let form = browser.start_form(&format!("{path}/devices/{}/revoke", device.session_id));
            write!(out,r#"<li><div>{name}<small>{channel} · {}</small></div>{form}<button class="quiet" aria-label="Revoke {name}">Revoke</button></form></li>"#,escape(&device.created_at)).unwrap();
        }
        out.push_str("</ul>");
    }
    out.push_str("</section>");
}

fn credentials(out: &mut String, browser: &Browser, path: &str, user: &User) {
    out.push_str("<section><h2>Account access</h2>");
    let action = if let Some(date) = &user.invitation_expires {
        write!(
            out,
            "<p>Invitation expires {}. Replacing it invalidates the previous link and QR code.</p>",
            escape(date)
        )
        .unwrap();
        "Replace invitation"
    } else {
        "Create invitation"
    };
    write!(out,r#"{}<button>{action}</button></form>
        <details><summary>Set password directly</summary>
        <p>Changing the password ends all sessions and cancels outstanding invitations.</p>
        {}<label>New password<input type="password" name="password" autocomplete="new-password" required></label>
        <label>Confirm password<input type="password" name="confirm" autocomplete="new-password" required></label>
        <button>Set password</button></form></details></section>"#,browser.start_form(&format!("{path}/invite")),browser.start_form(&format!("{path}/password"))).unwrap();
}

fn preferences(out: &mut String, browser: &Browser, path: &str, data: &Detail) {
    let language = escape(data.language.as_deref().unwrap_or_default());
    let streams = data
        .limits
        .max_streams
        .map(|v| v.to_string())
        .unwrap_or_default();
    let rate = data
        .limits
        .remote_bitrate
        .map(|v| v.to_string())
        .unwrap_or_default();
    write!(out,r#"<section><h2>Metadata</h2>{}
        <label>Language tag<input name="language" value="{language}" maxlength="16" placeholder="Library default"></label>
        <button>Save language</button></form></section>
        <section><h2>Streaming limits</h2><p>Leave a field empty for no limit.</p>{}
        <label>Simultaneous streams<input type="number" min="1" name="max_streams" value="{streams}"></label>
        <label>Remote bitrate per stream (bit/s)<input type="number" min="1" name="remote_bitrate" value="{rate}"></label>
        <button>Save limits</button></form></section>"#,browser.start_form(&format!("{path}/language")),browser.start_form(&format!("{path}/limits"))).unwrap();
}
