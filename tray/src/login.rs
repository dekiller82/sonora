//! Starting with the computer: off until chosen, only for this person, and without administrator rights.

use anyhow::{Context, Result};

/// Quotes one part of a Windows command line. Paths and addresses have no quotation marks in them.
#[cfg(windows)]
fn quote(s: &str) -> String {
    let end = &s[s.trim_end_matches('\\').len()..]; // these would escape the closing mark
    format!("\"{s}{end}\"")
}

/// Quotes one part of the Exec line of a desktop entry.
#[cfg(target_os = "linux")]
fn quote(s: &str) -> String {
    let mut q = String::from("\"");
    for c in s.chars() {
        match c {
            // Escaped for the quotation, and once more for the file.
            '\\' => q.push_str("\\\\\\\\"),
            '"' | '`' | '$' => q.extend(["\\\\", &c.to_string()]),
            '%' => q.push_str("%%"),
            c => q.push(c),
        }
    }
    q + "\""
}

pub struct Login {
    command: String,
}

impl Login {
    pub fn new(options: &[String]) -> Result<Self> {
        let exe = std::env::current_exe()?;
        let exe = exe.to_str().context("the folder of this program has unusual characters")?.to_owned();
        Ok(Self { command: std::iter::once(&exe).chain(options).map(|s| quote(s)).collect::<Vec<_>>().join(" ") })
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use windows_registry::CURRENT_USER;

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// Where the Task Manager notes what somebody switched off there.
    const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const NAME: &str = "Sonora Server";

    impl Login {
        pub fn on(&self) -> bool {
            let set = CURRENT_USER.open(RUN).and_then(|k| k.get_string(NAME)).is_ok_and(|c| c == self.command);
            let off = CURRENT_USER.open(APPROVED).and_then(|k| k.get_value(NAME)).is_ok_and(|v| v.first().is_some_and(|b| b & 1 == 1));
            set && !off
        }

        pub fn set(&self, on: bool) -> Result<()> {
            let run = CURRENT_USER.create(RUN)?;
            if on {
                if let Ok(k) = CURRENT_USER.options().read().write().open(APPROVED) {
                    let _ = k.remove_value(NAME);
                }
                run.set_string(NAME, &self.command)?;
            } else {
                run.remove_value(NAME)?;
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::*;
    use std::path::PathBuf;

    impl Login {
        fn file() -> Result<PathBuf> {
            let var = |n: &str| std::env::var_os(n).map(PathBuf::from).filter(|p| p.is_absolute());
            let config = var("XDG_CONFIG_HOME").or_else(|| Some(var("HOME")?.join(".config")));
            Ok(config.context("this account has no home folder")?.join("autostart/sonora-tray.desktop"))
        }

        fn entry(&self) -> String {
            format!("[Desktop Entry]\nType=Application\nName=Sonora Server\nExec={}\nTerminal=false\n", self.command)
        }

        pub fn on(&self) -> bool {
            Self::file().and_then(|f| Ok(std::fs::read_to_string(f)?)).is_ok_and(|t| t == self.entry())
        }

        pub fn set(&self, on: bool) -> Result<()> {
            let file = Self::file()?;
            if on {
                std::fs::create_dir_all(file.parent().context("no folder")?)?;
                std::fs::write(file, self.entry())?;
            } else {
                std::fs::remove_file(file)?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_paths() {
        #[cfg(windows)]
        assert_eq!([quote(r"C:\My music"), quote(r"D:\")], [r#""C:\My music""#, r#""D:\\""#]);
        #[cfg(target_os = "linux")]
        assert_eq!([quote("/a b/100%"), quote(r"/a$b\c")], [r#""/a b/100%%""#, r#""/a\\$b\\\\c""#]);
    }
}
