//! The package manager (npm, pnpm, yarn, bun) that started zfb, and how it
//! spells the commands zfb suggests.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PackageManager {
    Npm,
    Pnpm,
    YarnClassic,
    YarnBerry,
    Bun,
}

impl PackageManager {
    /// npm, pnpm, yarn and bun all export `npm_config_user_agent` (for example
    /// `pnpm/10.0.0 npm/? node/v24.0.0 linux x64`) to the processes they start,
    /// which is how `npm create zfb` and friends reach this binary.
    pub(crate) fn from_user_agent(agent: Option<&str>) -> Option<Self> {
        let first = agent?.split_whitespace().next()?;
        let (name, version) = first.split_once('/').unwrap_or((first, ""));
        match name {
            "npm" => Some(Self::Npm),
            "pnpm" => Some(Self::Pnpm),
            "bun" => Some(Self::Bun),
            "yarn" if version.starts_with("0.") || version.starts_with("1.") => {
                Some(Self::YarnClassic)
            }
            "yarn" => Some(Self::YarnBerry),
            _ => None,
        }
    }

    pub(crate) fn program(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::YarnClassic | Self::YarnBerry => "yarn",
            Self::Bun => "bun",
        }
    }

    pub(crate) fn install(self) -> &'static str {
        match self {
            Self::Npm => "npm install",
            Self::Pnpm => "pnpm install",
            Self::YarnClassic | Self::YarnBerry => "yarn install",
            Self::Bun => "bun install",
        }
    }

    pub(crate) fn run_dev(self) -> String {
        self.run_script("dev")
    }

    /// The way this package manager runs a `package.json` script.
    pub(crate) fn run_script(self, script: &str) -> String {
        match self {
            Self::Npm => format!("npm run {script}"),
            Self::Pnpm => format!("pnpm {script}"),
            Self::YarnClassic | Self::YarnBerry => format!("yarn {script}"),
            Self::Bun => format!("bun run {script}"),
        }
    }

    /// The package manager whose script runner started this process, read
    /// from the environment.
    pub(crate) fn launcher() -> Option<Self> {
        Self::from_user_agent(std::env::var("npm_config_user_agent").ok().as_deref())
    }

    /// Runs the published CLI without a `package.json` (node-free template).
    /// Yarn 1 has no `dlx`, and every Node install ships `npx`.
    pub(crate) fn exec_zfb_dev(self) -> &'static str {
        match self {
            Self::Npm | Self::YarnClassic => "npx @takazudo/zfb dev",
            Self::Pnpm => "pnpm dlx @takazudo/zfb dev",
            Self::YarnBerry => "yarn dlx @takazudo/zfb dev",
            Self::Bun => "bunx @takazudo/zfb dev",
        }
    }
}

/// Quote `word` for a POSIX shell, or for `cmd`/PowerShell on Windows, when
/// it has characters a shell would split or expand.
pub(crate) fn shell_quote(word: &str, windows: bool) -> String {
    let plain = word.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '-' | '_' | '.' | '@' | '+' | ',' | '=' | ':' | '/')
    });
    if plain && !word.is_empty() {
        word.to_string()
    } else if windows {
        format!("\"{word}\"")
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}
