//! Terminal input and output, replaceable in tests.
use std::io::{BufRead, IsTerminal, Write};

pub trait Term {
    fn say(&mut self, line: &str);
    fn ask(&mut self, prompt: &str) -> anyhow::Result<String>;
    /// Like `ask`, without echo.
    fn secret(&mut self, prompt: &str) -> anyhow::Result<String>;
    /// `MARZBAN_ADMIN_PASSWORD`, if set.
    fn env_password(&mut self) -> Option<String>;
}

pub struct Terminal;

fn read_line() -> anyhow::Result<String> {
    let mut s = String::new();
    anyhow::ensure!(
        std::io::stdin().lock().read_line(&mut s)? > 0,
        "no input (end of file)"
    );
    Ok(s.trim_end_matches(['\r', '\n']).to_string())
}

impl Term for Terminal {
    fn say(&mut self, line: &str) {
        // A closed pipe (`| head`) is not an error.
        let _ = writeln!(std::io::stdout(), "{line}");
    }
    fn ask(&mut self, prompt: &str) -> anyhow::Result<String> {
        eprint!("{prompt}");
        read_line()
    }
    fn secret(&mut self, prompt: &str) -> anyhow::Result<String> {
        if std::io::stdin().is_terminal() {
            Ok(rpassword::prompt_password(prompt)?)
        } else {
            read_line()
        }
    }
    fn env_password(&mut self) -> Option<String> {
        std::env::var(crate::PASSWORD_ENV)
            .ok()
            .filter(|p| !p.is_empty())
    }
}
