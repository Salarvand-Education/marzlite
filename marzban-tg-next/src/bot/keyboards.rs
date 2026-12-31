//! Inline keyboards. `callback_data` is limited to 64 bytes by Telegram, so
//! inbounds are referred to by index.
use crate::api::Keyboard;
use crate::panel::{Status, User};

pub fn main_menu() -> Keyboard {
    Keyboard::default()
        .row([
            ("🔁 System Info", "system".into()),
            ("♻️ Restart Xray", "restart".into()),
        ])
        .row([
            ("👥 Users", "users:1".into()),
            ("✏️ Edit All Users", "edit_all".into()),
        ])
        .row([("➕ Create User From Template", "tpl_add".into())])
        .row([("➕ Bulk User From Template", "tpl_bulk".into())])
        .row([("➕ Create User", "add".into())])
        .row([("➕ Create Bulk User", "bulk".into())])
}

pub fn edit_all_menu() -> Keyboard {
    Keyboard::default()
        .row([
            ("🗑 Delete Expired", "del_expired".into()),
            ("🗑 Delete Limited", "del_limited".into()),
        ])
        .row([
            ("🔋 Data (➕|➖)", "all_data".into()),
            ("📅 Time (➕|➖)", "all_time".into()),
        ])
        .row([
            ("➕ Add Inbound", "in_add".into()),
            ("➖ Remove Inbound", "in_rm".into()),
        ])
        .row([("🔙 Back", "cancel".into())])
}

pub fn cancel(back: String) -> Keyboard {
    Keyboard::default().row([("🔙 Cancel", back)])
}

pub fn confirm(nonce: u64) -> Keyboard {
    Keyboard::default().row([("Yes", format!("ok:{nonce}")), ("No", "cancel".into())])
}

/// `page` is `Some` when there is a list to go back to.
pub fn user_menu(username: &str, status: Status, page: Option<usize>) -> Keyboard {
    let toggle = if status == Status::Active {
        ("❌ Disable", format!("suspend:{username}"))
    } else {
        ("✅ Activate", format!("activate:{username}"))
    };
    let kb = Keyboard::default()
        .row([toggle, ("🗑 Delete", format!("delete:{username}"))])
        .row([
            ("🚫 Revoke Sub", format!("revoke:{username}")),
            ("✏️ Edit", format!("edit:{username}")),
        ])
        .row([
            ("📝 Edit Note", format!("note:{username}")),
            ("📡 Links", format!("links:{username}")),
        ])
        .row([
            ("🔁 Reset usage", format!("reset:{username}")),
            ("🔋 Charge", format!("charge:{username}")),
        ]);
    match page {
        Some(p) => kb.row([("🔙 Back", format!("users:{p}"))]),
        None => kb,
    }
}

pub fn user_list(users: &[User], page: usize, pages: usize) -> Keyboard {
    let mut kb = Keyboard(
        users
            .chunks(2)
            .map(|c| {
                c.iter()
                    .map(|u| {
                        let label =
                            format!("{} ({})", u.username, crate::format::status_icon(u.status));
                        (label, format!("user:{}:{page}", u.username))
                    })
                    .collect()
            })
            .collect(),
    );
    let mut nav = Vec::new();
    if page > 1 {
        nav.push(("⬅️ Previous".to_string(), format!("users:{}", page - 1)));
    }
    if page < pages {
        nav.push(("➡️ Next".to_string(), format!("users:{}", page + 1)));
    }
    if !nav.is_empty() {
        kb.0.push(nav);
    }
    kb.row([("🔙 Back", "cancel".into())])
}

pub fn links(username: &str) -> Keyboard {
    Keyboard::default()
        .row([
            ("🖼 Configs QRcode", format!("qr_cfg:{username}")),
            ("🚀 Sub QRcode", format!("qr_sub:{username}")),
        ])
        .row([("🔙 Back", format!("user:{username}"))])
}

pub fn random_username() -> Keyboard {
    Keyboard::default()
        .row([("🔡 Random Username", "random".into())])
        .row([("🔙 Cancel", "cancel".into())])
}

pub fn status_select() -> Keyboard {
    Keyboard::default()
        .row([
            ("🟢 active", "status:active".into()),
            ("🟣 onhold", "status:onhold".into()),
        ])
        .row([("🔙 Back", "cancel".into())])
}
