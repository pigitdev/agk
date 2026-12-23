//! Read-only SSH machine check script and strict output parser.
//!
//! One SSH connection gathers OS, cores, memory, free disk under `folder`,
//! 1-minute load average, optional GPU, active plan count, `command -v` for
//! each tool, read-only `git ls-remote` reachability, and `sudo -n true`.
//! Nothing is created or modified on the machine.

use std::time::Duration;

use snout_agent::{
    MachineCheck, MachineCheckOutcome, MachineTool, RemoteReachability, parse_host_target,
    validate_machine_folder,
};

use super::ssh::{SSH_FAILED, SshErrorKind, SshRunner, classify_ssh_error, shell_quote};

const BEGIN_MARKER: &str = "SNOUT_CHECK_BEGIN";
const END_MARKER: &str = "SNOUT_CHECK_END";

/// Tools checked by default when adding or testing a machine in `/machines`.
pub const DEFAULT_PROBE_TOOLS: &[&str] =
    &["git", "cargo", "node", "pnpm", "rsync", "ast-grep", "sh"];

/// Parameters for one read-only SSH check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckRequest {
    /// Working folder on the machine (e.g. `~/snout-work`). Never created by the check.
    pub folder: String,
    /// Tools to probe with `command -v`. Always includes `git`, `rsync`, and `sh`.
    pub tools: Vec<String>,
    /// Optional `(display_label, remote_url)` to probe read-only with `git ls-remote`.
    pub remote: Option<(String, String)>,
    /// The folder of the plan that asks, whose own commands don't make the
    /// machine busy.
    pub own_plan: Option<String>,
}

impl CheckRequest {
    pub fn new(folder: impl Into<String>) -> Self {
        Self {
            folder: folder.into(),
            tools: DEFAULT_PROBE_TOOLS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            remote: Some((
                "github.com".to_owned(),
                "https://github.com/git/git.git".to_owned(),
            )),
            own_plan: None,
        }
    }

    /// Add extra tools (e.g. from a plan's checks), preserving order and
    /// deduplicating.
    pub fn with_extra_tools(mut self, extra: &[String]) -> Self {
        for tool in extra {
            if !self
                .tools
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(tool))
            {
                self.tools.push(tool.clone());
            }
        }
        self
    }

    pub fn with_remote(mut self, label: impl Into<String>, url: impl Into<String>) -> Self {
        self.remote = Some((label.into(), url.into()));
        self
    }

    /// Ask only what decides whether the machine takes work now, for the
    /// plan whose folder there is `folder`: a plan asks before each task.
    pub fn for_plan(mut self, folder: impl Into<String>, tools: &[String]) -> Self {
        self.own_plan = Some(folder.into());
        self.tools = tools.to_vec();
        self.remote = None;
        self
    }

    pub fn without_remote(mut self) -> Self {
        self.remote = None;
        self
    }
}

/// Build the read-only POSIX shell script executed over one SSH connection.
pub fn build_check_script(request: &CheckRequest) -> String {
    let mut tools = request.tools.clone();
    for required in ["git", "rsync", "sh"] {
        if !tools.iter().any(|t| t == required) {
            tools.push(required.to_owned());
        }
    }

    let folder_quoted = shell_quote(&request.folder);
    let mut script = String::new();
    script.push_str("set +e\n");
    script.push_str("printf 'SNOUT_CHECK_BEGIN\\n'\n");
    // OS pretty name and uname -sr
    script.push_str(
        "UNAME_OUT=$(uname -sr 2>/dev/null || printf 'unknown')\n\
         OS_NAME=''\n\
         if [ -r /etc/os-release ]; then\n\
           OS_NAME=$(awk -F= '/^PRETTY_NAME=/{v=$2; gsub(/^\"|\"$/, \"\", v); print v; exit}' /etc/os-release 2>/dev/null)\n\
         elif command -v sw_vers >/dev/null 2>&1; then\n\
           OS_NAME=\"$(sw_vers -productName 2>/dev/null) $(sw_vers -productVersion 2>/dev/null)\"\n\
         fi\n\
         [ -n \"$OS_NAME\" ] || OS_NAME=\"$UNAME_OUT\"\n\
         printf 'OS=%s\\n' \"$OS_NAME\"\n\
         printf 'UNAME=%s\\n' \"$UNAME_OUT\"\n",
    );
    // Cores
    script.push_str(
        "CORES=''\n\
         if command -v nproc >/dev/null 2>&1; then\n\
           CORES=$(nproc 2>/dev/null)\n\
         elif command -v getconf >/dev/null 2>&1; then\n\
           CORES=$(getconf _NPROCESSORS_ONLN 2>/dev/null)\n\
         elif command -v sysctl >/dev/null 2>&1; then\n\
           CORES=$(sysctl -n hw.ncpu 2>/dev/null)\n\
         fi\n\
         printf 'CORES=%s\\n' \"$CORES\"\n",
    );
    // Memory in bytes
    script.push_str(
        "MEM_BYTES=''\n\
         if command -v free >/dev/null 2>&1; then\n\
           MEM_BYTES=$(free -b 2>/dev/null | awk '/^Mem:/{print $2; exit}')\n\
         fi\n\
         if [ -z \"$MEM_BYTES\" ] && [ -r /proc/meminfo ]; then\n\
           MEM_BYTES=$(awk '/^MemTotal:/{printf \"%.0f\\n\", $2 * 1024; exit}' /proc/meminfo 2>/dev/null)\n\
         fi\n\
         if [ -z \"$MEM_BYTES\" ] && command -v sysctl >/dev/null 2>&1; then\n\
           MEM_BYTES=$(sysctl -n hw.memsize 2>/dev/null)\n\
         fi\n\
         printf 'MEM_BYTES=%s\\n' \"$MEM_BYTES\"\n",
    );
    // Free disk under folder (read-only: walk up to nearest existing ancestor)
    script.push_str(&format!(
        "RAW_FOLDER={folder_quoted}\n\
         case \"$RAW_FOLDER\" in\n\
           '~') TARGET=\"$HOME\" ;;\n\
           '~/'*) TARGET=\"$HOME/${{RAW_FOLDER#'~/'}}\" ;;\n\
           *) TARGET=\"$RAW_FOLDER\" ;;\n\
         esac\n\
         CHECK_DIR=\"$TARGET\"\n\
         while [ ! -d \"$CHECK_DIR\" ] && [ \"$CHECK_DIR\" != '/' ] && [ \"$CHECK_DIR\" != '.' ]; do\n\
           CHECK_DIR=$(dirname \"$CHECK_DIR\")\n\
         done\n\
         [ -d \"$CHECK_DIR\" ] || CHECK_DIR=\"$HOME\"\n\
         DISK_FREE_BYTES=$(df -Pk \"$CHECK_DIR\" 2>/dev/null | awk 'NR==2{{printf \"%.0f\\n\", $4 * 1024; exit}}')\n\
         printf 'DISK_FREE_BYTES=%s\\n' \"$DISK_FREE_BYTES\"\n"
    ));
    // 1-minute load average
    script.push_str(
        "LOAD_1M=''\n\
         if [ -r /proc/loadavg ]; then\n\
           LOAD_1M=$(awk '{print $1; exit}' /proc/loadavg 2>/dev/null)\n\
         else\n\
           LOAD_1M=$(uptime 2>/dev/null | awk -F'load average[s]*:' '{gsub(/,/, \"\", $2); split($2, a, \" \"); print a[1]; exit}')\n\
         fi\n\
         printf 'LOAD_1M=%s\\n' \"$LOAD_1M\"\n",
    );
    // Optional GPU
    let describe = if request.own_plan.is_some() {
        "false"
    } else {
        "true"
    };
    script.push_str(&format!("DESCRIBE={describe}\n"));
    script.push_str(
        "GPU=''\n\
         if $DESCRIBE && command -v nvidia-smi >/dev/null 2>&1; then\n\
           GPU=$(nvidia-smi --query-gpu=name --format=csv,noheader 2>/dev/null | head -n 1)\n\
         fi\n\
         printf 'GPU=%s\\n' \"$GPU\"\n",
    );
    // Plans with a command running under TARGET (read-only). Each command
    // leaves a file named by its process, so one left by a crash counts for
    // nothing once that process is gone. The older name is from when Snout was
    // called AGK.
    let own_plan = shell_quote(request.own_plan.as_deref().unwrap_or_default());
    script.push_str(&format!(
        "ACTIVE_PLANS=0\n\
         OWN_PLAN={own_plan}\n\
         if [ -d \"$TARGET\" ]; then\n\
           for d in \"$TARGET\"/*/; do\n\
             d=${{d%/}}\n\
             [ \"${{d##*/}}\" != \"$OWN_PLAN\" ] || continue\n\
             for f in \"$d\"/.snout-plan-active.* \"$d\"/.agk-plan-active.*; do\n\
               if [ -e \"$f\" ] && kill -0 \"${{f##*.}}\" 2>/dev/null; then\n\
                 ACTIVE_PLANS=$((ACTIVE_PLANS + 1))\n\
                 break\n\
               fi\n\
             done\n\
           done\n\
         fi\n\
         printf 'ACTIVE_PLANS=%s\\n' \"$ACTIVE_PLANS\"\n"
    ));
    // Tools via command -v
    for tool in &tools {
        if !is_safe_tool_name(tool) {
            continue;
        }
        let quoted = shell_quote(tool);
        // Only tools Snout knows are asked for a version. A tool a plan names is
        // looked up with `command -v` and never run.
        let known = DEFAULT_PROBE_TOOLS.contains(&tool.as_str());
        let version_cmd = if request.own_plan.is_some() || !known || tool == "sh" || tool == "rsync"
        {
            String::new()
        } else {
            format!("V=$({quoted} --version 2>&1 | head -n 1 | tr '\\r\\n|' '   '); ")
        };
        script.push_str(&format!(
            "if command -v {quoted} >/dev/null 2>&1; then\n\
               V=''; {version_cmd}printf 'TOOL=%s|found|%s\\n' {quoted} \"$V\"\n\
             else\n\
               printf 'TOOL=%s|missing|\\n' {quoted}\n\
             fi\n"
        ));
    }
    // Optional read-only remote reachability via git ls-remote
    if let Some((label, url)) = &request.remote
        && !label.contains(['\n', '\r', '|'])
        && !url.contains(['\n', '\r'])
    {
        let label_q = shell_quote(label);
        let url_q = shell_quote(url);
        script.push_str(&format!(
            "if command -v git >/dev/null 2>&1 && GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND='ssh -o BatchMode=yes -o StrictHostKeyChecking=yes' git ls-remote --exit-code {url_q} HEAD >/dev/null 2>&1; then\n\
               printf 'REMOTE=%s|ok\\n' {label_q}\n\
             else\n\
               printf 'REMOTE=%s|no\\n' {label_q}\n\
             fi\n"
        ));
    }
    // Non-interactive read-only sudo check
    script.push_str(
        "if $DESCRIBE && command -v sudo >/dev/null 2>&1 && sudo -n true >/dev/null 2>&1; then\n\
           printf 'SUDO=ok\\n'\n\
         else\n\
           printf 'SUDO=no\\n'\n\
         fi\n",
    );
    script.push_str("printf 'SNOUT_CHECK_END\\n'\n");
    script
}

/// Run the read-only check on `host` using `runner`.
pub async fn check_machine(
    runner: &dyn SshRunner,
    host: &str,
    request: &CheckRequest,
) -> MachineCheckOutcome {
    let target = match parse_host_target(host) {
        Ok(target) => target,
        Err(error) => {
            return MachineCheckOutcome::Offline {
                detail: error.to_string(),
                last_answered: None,
            };
        }
    };
    if let Err(error) = validate_machine_folder(&request.folder) {
        return MachineCheckOutcome::ParseError {
            detail: error.to_string(),
            elapsed_ms: 0,
        };
    }

    let script = build_check_script(request);
    let output = match runner.run(&target, &script).await {
        Ok(output) => output,
        Err(error) => {
            return MachineCheckOutcome::Offline {
                detail: error.to_string(),
                last_answered: None,
            };
        }
    };
    let elapsed_ms = u64::try_from(output.elapsed.as_millis()).unwrap_or(u64::MAX);
    if !output.success() && output.status_code != Some(SSH_FAILED) {
        // ssh connected and the script itself failed: the machine answered,
        // so it isn't offline.
        let status = output
            .status_code
            .map_or_else(|| "a signal".to_owned(), |code| format!("status {code}"));
        let detail = first_meaningful_line(&output.stderr).map_or_else(
            || format!("The check ended with {status} on the machine"),
            |line| format!("The check ended with {status} on the machine: {line}"),
        );
        return MachineCheckOutcome::ParseError { detail, elapsed_ms };
    }
    if !output.success() {
        let detail = first_meaningful_line(&output.stderr)
            .or_else(|| first_meaningful_line(&output.stdout))
            .unwrap_or_else(|| {
                format!(
                    "ssh exited with status {}",
                    output
                        .status_code
                        .map_or_else(|| "unknown".to_owned(), |code| code.to_string())
                )
            });
        return match classify_ssh_error(&output.stderr) {
            SshErrorKind::UnknownHostKey => {
                MachineCheckOutcome::UnknownHostKey { detail, elapsed_ms }
            }
            SshErrorKind::Unreachable => MachineCheckOutcome::Offline {
                detail,
                last_answered: None,
            },
        };
    }

    match parse_check_output(&output.stdout, output.elapsed) {
        Ok(check) => MachineCheckOutcome::Ready(check),
        Err(detail) => MachineCheckOutcome::ParseError { detail, elapsed_ms },
    }
}

/// Strictly parse the stdout of [`build_check_script`].
///
/// Any login banner/MOTD before `SNOUT_CHECK_BEGIN` is ignored; missing markers
/// or malformed required fields return an error rather than guessing.
pub fn parse_check_output(stdout: &str, elapsed: Duration) -> Result<MachineCheck, String> {
    let mut in_block = false;
    let mut saw_end = false;

    let mut os: Option<String> = None;
    let mut uname: Option<String> = None;
    let mut cores: Option<u32> = None;
    let mut memory_bytes: Option<u64> = None;
    let mut disk_free_bytes: Option<u64> = None;
    let mut load_1m: Option<f64> = None;
    let mut gpu: Option<String> = None;
    let mut active_plans: u32 = 0;
    let mut tools: Vec<MachineTool> = Vec::new();
    let mut remotes: Vec<RemoteReachability> = Vec::new();
    let mut has_sudo = false;

    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if !in_block {
            if line == BEGIN_MARKER {
                in_block = true;
            }
            continue;
        }
        if line == END_MARKER {
            saw_end = true;
            break;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("malformed check line `{line}`"));
        };
        match key {
            "OS" => {
                let cleaned = shorten_os_name(value.trim());
                if !cleaned.is_empty() {
                    os = Some(cleaned);
                }
            }
            "UNAME" => {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    uname = Some(trimmed.to_owned());
                }
            }
            "CORES" => {
                let parsed: u32 = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid CORES value `{}`", value.trim()))?;
                if parsed == 0 {
                    return Err("CORES must be greater than zero".to_owned());
                }
                cores = Some(parsed);
            }
            "MEM_BYTES" => {
                let parsed: u64 = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid MEM_BYTES value `{}`", value.trim()))?;
                if parsed == 0 {
                    return Err("MEM_BYTES must be greater than zero".to_owned());
                }
                memory_bytes = Some(parsed);
            }
            "DISK_FREE_BYTES" => {
                let parsed: u64 = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid DISK_FREE_BYTES value `{}`", value.trim()))?;
                disk_free_bytes = Some(parsed);
            }
            "LOAD_1M" => {
                let cleaned = value.trim().trim_end_matches(',');
                let parsed: f64 = cleaned
                    .parse()
                    .map_err(|_| format!("invalid LOAD_1M value `{cleaned}`"))?;
                if !parsed.is_finite() || parsed < 0.0 {
                    return Err(format!("invalid LOAD_1M value `{cleaned}`"));
                }
                load_1m = Some(parsed);
            }
            "GPU" => {
                let trimmed = shorten_gpu_name(value.trim());
                if !trimmed.is_empty() {
                    gpu = Some(trimmed);
                }
            }
            "ACTIVE_PLANS" => {
                active_plans = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid ACTIVE_PLANS value `{}`", value.trim()))?;
            }
            "TOOL" => {
                let mut parts = value.splitn(3, '|');
                let name = parts
                    .next()
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| format!("missing tool name in `{line}`"))?;
                let status = parts
                    .next()
                    .ok_or_else(|| format!("missing tool status in `{line}`"))?;
                let raw_version = parts.next().unwrap_or("");
                let found = match status {
                    "found" => true,
                    "missing" => false,
                    other => return Err(format!("invalid tool status `{other}` in `{line}`")),
                };
                let version = found
                    .then(|| extract_short_version(name, raw_version))
                    .flatten();
                tools.push(MachineTool {
                    name: name.to_owned(),
                    found,
                    version,
                });
            }
            "REMOTE" => {
                let Some((target, status)) = value.split_once('|') else {
                    return Err(format!("malformed REMOTE line `{line}`"));
                };
                let reachable = match status {
                    "ok" => true,
                    "no" => false,
                    other => return Err(format!("invalid REMOTE status `{other}`")),
                };
                remotes.push(RemoteReachability {
                    target: target.to_owned(),
                    reachable,
                });
            }
            "SUDO" => match value.trim() {
                "ok" => has_sudo = true,
                "no" => has_sudo = false,
                other => return Err(format!("invalid SUDO status `{other}`")),
            },
            other => return Err(format!("unknown check field `{other}`")),
        }
    }

    if !in_block {
        return Err("missing SNOUT_CHECK_BEGIN marker in SSH output".to_owned());
    }
    if !saw_end {
        return Err("truncated SSH check output (missing SNOUT_CHECK_END)".to_owned());
    }

    let uname = uname.ok_or_else(|| "missing UNAME field in check output".to_owned())?;
    let os = os.unwrap_or_else(|| uname.clone());
    let cores = cores.ok_or_else(|| "missing CORES field in check output".to_owned())?;
    let memory_bytes =
        memory_bytes.ok_or_else(|| "missing MEM_BYTES field in check output".to_owned())?;
    let disk_free_bytes = disk_free_bytes
        .ok_or_else(|| "missing DISK_FREE_BYTES field in check output".to_owned())?;
    let load_1m = load_1m.ok_or_else(|| "missing LOAD_1M field in check output".to_owned())?;

    Ok(MachineCheck {
        os,
        uname,
        cores,
        memory_bytes,
        disk_free_bytes,
        load_1m,
        gpu,
        active_plans,
        tools,
        remotes,
        has_sudo,
        known_host: true,
        elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
    })
}

pub(crate) fn is_safe_tool_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '+'))
}

fn first_meaningful_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// Shorten verbose `/etc/os-release` names like `Ubuntu 24.04.2 LTS` to `Ubuntu 24.04`.
fn shorten_os_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("Ubuntu ") {
        let mut parts = rest.split_whitespace();
        if let Some(version) = parts.next() {
            let short = version.split('.').take(2).collect::<Vec<_>>().join(".");
            return format!("Ubuntu {short}");
        }
    }
    trimmed.to_owned()
}

/// Shorten verbose GPU strings like `NVIDIA GeForce RTX 4090` to `RTX 4090`.
fn shorten_gpu_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("NVIDIA GeForce ") {
        return rest.to_owned();
    }
    if let Some(rest) = trimmed.strip_prefix("NVIDIA ") {
        return rest.to_owned();
    }
    trimmed.to_owned()
}

/// Extract a concise version like `2.49`, `1.95`, `22`, `10` from `--version` output.
fn extract_short_version(tool: &str, raw: &str) -> Option<String> {
    let version = raw.split_whitespace().find_map(|token| {
        let cleaned = token
            .trim_start_matches('v')
            .trim_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '.');
        let mut segments = cleaned.split('.');
        let major = segments.next()?;
        let minor = segments.next()?;
        if major.chars().all(|ch| ch.is_ascii_digit())
            && !major.is_empty()
            && minor.chars().all(|ch| ch.is_ascii_digit())
            && !minor.is_empty()
        {
            Some((major.to_owned(), minor.to_owned()))
        } else {
            None
        }
    })?;
    match tool {
        "node" | "pnpm" => Some(version.0),
        _ => Some(format!("{}.{}", version.0, version.1)),
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;

    use anyhow::Result;
    use snout_agent::ParsedHostTarget;

    use super::*;
    use crate::machines::ssh::SshCommandOutput;

    struct RecordedRunner {
        output: SshCommandOutput,
    }

    impl SshRunner for RecordedRunner {
        fn run<'a>(
            &'a self,
            _target: &'a ParsedHostTarget,
            _remote_script: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<SshCommandOutput>> + Send + 'a>> {
            let output = self.output.clone();
            Box::pin(async move { Ok(output) })
        }
    }

    const UBUNTU_BUILD_BOX: &str = "\
Welcome to Ubuntu 24.04.1 LTS (GNU/Linux 6.8.0-45-generic x86_64)
Last login: Tue Dec 12 08:00:00 2026 from 10.0.0.2
SNOUT_CHECK_BEGIN
OS=Ubuntu 24.04.1 LTS
UNAME=Linux 6.8.0-45-generic
CORES=16
MEM_BYTES=66571993088
DISK_FREE_BYTES=440234147840
LOAD_1M=0.40
GPU=
ACTIVE_PLANS=0
TOOL=git|found|git version 2.49.0
TOOL=cargo|found|cargo 1.95.0 (abc123 2026-09-01)
TOOL=node|found|v22.14.0
TOOL=pnpm|found|10.8.1
TOOL=rsync|found|
TOOL=ast-grep|missing|
TOOL=sh|found|
REMOTE=github.com|no
SUDO=no
SNOUT_CHECK_END
";

    const GPU_BOX_OUTPUT: &str = "\
SNOUT_CHECK_BEGIN
OS=Ubuntu 24.04.1 LTS
UNAME=Linux 6.8.0
CORES=8
MEM_BYTES=68719476736
DISK_FREE_BYTES=1319413953331
LOAD_1M=1.25
GPU=NVIDIA GeForce RTX 4090
ACTIVE_PLANS=0
TOOL=git|found|git version 2.43.0
TOOL=rsync|found|
TOOL=sh|found|
REMOTE=github.com|ok
SUDO=ok
SNOUT_CHECK_END
";

    #[test]
    fn parses_recorded_ubuntu_output_matching_board_step_b() {
        let check = parse_check_output(UBUNTU_BUILD_BOX, Duration::from_millis(1800)).unwrap();
        assert_eq!(check.os, "Ubuntu 24.04");
        assert_eq!(check.cores, 16);
        assert_eq!(
            check.detail_summary(),
            "Ubuntu 24.04 · 16 cores · 62 GB · 410 GB free · load 0.4 of 16"
        );
        assert_eq!(check.list_summary(), "16 cores · 62 GB · 410 GB free");
        assert!(check.has_tool("git"));
        assert!(check.has_tool("cargo"));
        assert!(check.has_tool("node"));
        assert!(check.has_tool("pnpm"));
        assert!(check.has_tool("rsync"));
        assert!(!check.has_tool("ast-grep"));
        assert!(!check.reaches_remote("github.com"));
        assert!(!check.has_sudo);
        assert!(check.known_host);
        assert_eq!(check.elapsed_ms, 1800);

        let labels: Vec<String> = check
            .tools
            .iter()
            .filter(|tool| tool.found)
            .map(MachineTool::display_label)
            .collect();
        assert_eq!(
            labels,
            [
                "git 2.49",
                "cargo 1.95",
                "node 22",
                "pnpm 10",
                "rsync",
                "sh"
            ]
        );
    }

    #[test]
    fn parses_gpu_machine_summary_with_terabyte_disk() {
        let check = parse_check_output(GPU_BOX_OUTPUT, Duration::from_millis(900)).unwrap();
        assert_eq!(check.gpu.as_deref(), Some("RTX 4090"));
        assert_eq!(check.list_summary(), "8 cores · RTX 4090 · 1.2 TB");
        assert!(check.reaches_remote("github.com"));
        assert!(check.has_sudo);
    }

    #[test]
    fn rejects_truncated_or_malformed_check_outputs() {
        // Missing markers altogether.
        assert!(parse_check_output("hello world\n", Duration::ZERO).is_err());

        // Truncated before SNOUT_CHECK_END.
        let truncated = "SNOUT_CHECK_BEGIN\nUNAME=Linux 6.8\nCORES=8\n";
        assert!(parse_check_output(truncated, Duration::ZERO).is_err());

        // Bad numeric field.
        let bad_load = "\
SNOUT_CHECK_BEGIN
UNAME=Linux 6.8
CORES=8
MEM_BYTES=1024
DISK_FREE_BYTES=1024
LOAD_1M=NaN
SNOUT_CHECK_END
";
        assert!(parse_check_output(bad_load, Duration::ZERO).is_err());

        // Zero cores.
        let zero_cores = "\
SNOUT_CHECK_BEGIN
UNAME=Linux 6.8
CORES=0
MEM_BYTES=1024
DISK_FREE_BYTES=1024
LOAD_1M=0.1
SNOUT_CHECK_END
";
        assert!(parse_check_output(zero_cores, Duration::ZERO).is_err());
    }

    #[tokio::test]
    async fn check_machine_distinguishes_ready_unknown_host_key_and_offline() {
        let request = CheckRequest::new("~/snout-work");

        let ready_runner = RecordedRunner {
            output: SshCommandOutput {
                status_code: Some(0),
                stdout: UBUNTU_BUILD_BOX.to_owned(),
                stderr: String::new(),
                elapsed: Duration::from_millis(1800),
            },
        };
        let outcome = check_machine(&ready_runner, "build-box", &request).await;
        assert!(matches!(outcome, MachineCheckOutcome::Ready(c) if c.cores == 16));

        let unknown_key_runner = RecordedRunner {
            output: SshCommandOutput {
                status_code: Some(255),
                stdout: String::new(),
                stderr:
                    "No ED25519 host key is known for new-box.\nHost key verification failed.\n"
                        .to_owned(),
                elapsed: Duration::from_millis(250),
            },
        };
        let outcome = check_machine(&unknown_key_runner, "new-box", &request).await;
        assert!(matches!(
            outcome,
            MachineCheckOutcome::UnknownHostKey { .. }
        ));

        let offline_runner = RecordedRunner {
            output: SshCommandOutput {
                status_code: Some(255),
                stdout: String::new(),
                stderr: "ssh: connect to host mini.local port 22: Connection refused\n".to_owned(),
                elapsed: Duration::from_millis(500),
            },
        };
        let outcome = check_machine(&offline_runner, "mini", &request).await;
        assert!(matches!(outcome, MachineCheckOutcome::Offline { .. }));

        // The machine answered and the script failed there: not offline.
        let script_failed_runner = RecordedRunner {
            output: SshCommandOutput {
                status_code: Some(127),
                stdout: String::new(),
                stderr: "sh: 1: sh: not found\n".to_owned(),
                elapsed: Duration::from_millis(400),
            },
        };
        let outcome = check_machine(&script_failed_runner, "odd-box", &request).await;
        let MachineCheckOutcome::ParseError { detail, .. } = outcome else {
            panic!("expected the script failure to be reported, got {outcome:?}");
        };
        assert!(detail.contains("status 127"), "{detail}");
        assert!(detail.contains("not found"), "{detail}");
    }

    #[test]
    fn numbers_print_in_full_and_plan_tools_are_never_run() {
        let script = build_check_script(
            &CheckRequest::new("~/snout-work").with_extra_tools(&["deploy-prod".to_owned()]),
        );
        assert!(!script.contains("print $2 * 1024"));
        assert!(!script.contains("print $4 * 1024"));
        assert!(script.contains("printf \"%.0f\\n\", $2 * 1024"));
        assert!(script.contains("command -v 'deploy-prod'"));
        assert!(!script.contains("'deploy-prod' --version"));
        assert!(script.contains("'cargo' --version"));
    }

    #[test]
    fn check_script_is_read_only_and_never_creates_directories() {
        let script = build_check_script(&CheckRequest::new("~/snout-work"));
        assert!(!script.contains("mkdir"));
        assert!(!script.contains("touch "));
        assert!(script.contains("uname -sr"));
        assert!(script.contains("nproc"));
        assert!(script.contains("free -b"));
        assert!(script.contains("df -Pk"));
        assert!(script.contains("command -v 'git'"));
        assert!(script.contains("command -v 'rsync'"));
        assert!(script.contains("command -v 'sh'"));
        assert!(script.contains("git ls-remote"));
    }
}
