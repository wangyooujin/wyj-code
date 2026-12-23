//! 工具描述集中管理（英文原创措辞，模型侧文本）。
//!
//! 工具描述发给模型而非用户，统一英文、不走 i18n：避免模型行为随 locale
//! 漂移，且保持 `&'static str` 零开销。用户可见的工具输出仍可本地化。

pub const READ: &str = "Reads a file from the filesystem. Returns content with line-number prefixes (`N\\tcontent`). Supports offset/limit for reading a slice of a large file — files over 200KB must be read in slices. Image files (png/jpg/gif/webp/bmp) are returned as actual images you can see. Prefer this tool over `cat`/`head`/`tail` in Bash. Multiple Read calls in one response run in parallel.";

pub const WRITE: &str = "Writes content to a file, replacing anything already there. You MUST Read an existing file before overwriting it. Parent directories are created automatically. Prefer Edit for partial changes to existing files; use Write only for new files or full rewrites.";

pub const EDIT: &str = "Performs an exact string replacement in a file. You MUST Read the file first — old_string has to match the current content exactly, including indentation and whitespace. old_string must be unique in the file, or set replace_all=true to replace every occurrence. If the match fails, re-Read the file and adjust. Prefer this over `sed -i` in Bash.";

pub const BASH: &str = "Executes a command in the system shell and returns stdout/stderr. Use it for builds, tests, git, and package managers. Do NOT use it for file reading or searching — use Read/Grep/Glob instead, they are faster and formatted for you. When a command must search file contents anyway (filtering a live stream, a pipe stage, matching command output), use `rg`, never `grep` — never emit `grep` in a command. Use absolute paths and avoid `cd`. Quote paths containing spaces. Long-running commands are killed at the timeout (default 120s, max 600s); for processes meant to keep running (dev servers, watchers), set run_in_background=true and read output later with BashOutput. Launching a desktop application is an ordinary command (macOS `open -a \"App Name\"`, Windows `start \"\" \"App Name\"`) and uses the same approval as any other command. Output over 30KB is truncated keeping head and tail.";

pub const GLOB: &str = "Finds files by glob pattern (`**/*.rs`, `src/**/*.test.ts`, ...). Respects .gitignore. Returns absolute paths. Use this instead of `find` in Bash. Can run in parallel with other read-only calls.";

pub const GREP: &str = "Searches file contents with a regular expression. Respects .gitignore and skips binary files. output_mode: files_with_matches (default, paths only), content (matching lines as `path:line:text`, supports -A/-B/-C context lines), or count (per-file match counts). Use this instead of `grep`/`rg` in Bash. Can run in parallel with other read-only calls.";

pub const WEBFETCH: &str = "Fetches a URL and converts the page to plain text (HTML tags stripped, capped at 50KB). Good for docs, READMEs, and API references. Cannot execute JavaScript, so client-rendered pages may come back empty. Can run in parallel with other read-only calls.";

pub const WEBSEARCH: &str = "Searches the web and returns ranked results — title, URL, a short snippet, and the publish date when the backend provides one — plus a synthesized answer when available. Use it for current events, up-to-date facts, library/API docs, or anything beyond your training cutoff. Results are snippets, not page content: follow up with WebFetch on the most promising URL to read it in full. Narrow with `include_domains` and the recency `time_range` rather than restating the query. Can run in parallel with other read-only calls.";

pub const TODO_WRITE: &str = "Create and update the task list shown in the TUI panel. Each call replaces the whole list, so always pass every item. Exactly one task may be in_progress at a time — mark the previous one completed when you start the next; if you leave multiple in_progress (or leave an earlier item in_progress after later ones are completed), the runtime auto-completes the stale ones. status: pending | in_progress | completed. Every successful write also syncs `.wyj-code/progress.md` on disk (survives context compaction within this session; a brand-new conversation clears it). Call once at the start of multi-step work, then update when you finish a step — not after every tool call. Before your final answer, call TodoWrite once more so finished items are marked completed and obsolete pending items are removed.";

pub const ASK_QUESTION: &str = "Presents the user a structured questionnaire (1-4 questions, each with 2-4 options) and waits for their answers. Use it only at genuine decision points — ambiguous requirements or choices only the user can make. Do not use it for anything you can resolve yourself from the code or sensible defaults. An \"Other\" free-text option is appended to every question automatically.";

pub const EXIT_PLAN_MODE: &str = "Call this when you are in plan mode and have finished designing the implementation plan. Pass the complete plan (Markdown) as the `plan` parameter; the user reviews it and, on approval, the previous execution mode is restored automatically. Do not ask for approval in prose — this tool IS the approval request.";

/// Auto/Bypass 下模型主动请求进入 Plan（偏保守：默认档）。
pub const ENTER_PLAN_MODE_CONSERVATIVE: &str = r#"Request entering plan mode so you can explore and design an approach before changing code. The user must approve. Use this only when the implementation approach is genuinely unclear or high-impact.

## When to use
Use EnterPlanMode when ANY of these apply:
1. Significant architectural ambiguity — multiple reasonable approaches that meaningfully affect the codebase
2. Unclear requirements — you need to explore and clarify before you can make progress
3. High-risk or hard-to-revert changes — schema/migrations, auth, permissions, destructive refactors
4. Large multi-module work where local choices would break global consistency

## When NOT to use
Skip plan mode when you can reasonably infer the right approach:
- Straightforward tasks even if they touch multiple files
- Specific requests with a clear implementation path
- Features that follow an obvious existing pattern (button, endpoint, typo, null check)
- Bug fixes that are clear once the root cause is understood
- Pure research/exploration (use the Agent tool with Explore instead)
- The user already said to just start ("just do it", "implement X")

When in doubt, prefer starting work and using AskQuestion for a single concrete choice rather than a full planning phase. This tool REQUIRES user approval."#;

/// Auto/Bypass 下模型主动请求进入 Plan（偏积极）。
pub const ENTER_PLAN_MODE_PROACTIVE: &str = r#"Request entering plan mode so you can explore and design an approach before changing code. The user must approve. Prefer this for non-trivial implementation work so you get sign-off before writing code.

## When to use
Prefer EnterPlanMode for implementation tasks unless they are simple. Use it when ANY of these apply:
1. New feature implementation with open design choices
2. Multiple valid approaches (caching, state management, protocols, …)
3. Changes that affect existing behavior or structure
4. Architectural decisions between patterns or technologies
5. Likely multi-file work (more than 2–3 files)
6. Unclear requirements that need exploration first
7. User preferences matter — if you would call AskQuestion about the approach, enter plan mode instead

## When NOT to use
Only skip for simple tasks:
- Single-line or few-line fixes (typos, obvious bugs, small tweaks)
- Adding a single function with clear requirements
- Tasks where the user gave very specific, detailed instructions
- Pure research/exploration (use the Agent tool with Explore instead)

If unsure, err on the side of planning. This tool REQUIRES user approval."#;

/// SubAgent 工具描述模板：`{types}` 处由运行时替换为可用类型列表。
pub const SUB_AGENT_TEMPLATE: &str = "Use this tool when you need to launch a new agent to handle complex, multi-faceted work that requires multiple steps or involves a research task. Each subagent operates independently with its own context, so when delegating work, provide clear, specific instructions about what the subagent should accomplish and any constraints or requirements it should follow.\n\nWhen using the Agent tool, you can specify the `subagent_type` to indicate which agent variant to use:\n\n{types}\n\nEach subagent has its own context window — the only context it sees is what you put in `prompt` and what it returns to you in its final message. Intermediate tool calls, file reads, and exploration output stay inside the subagent and do NOT pollute your main conversation.\n\nDelegate only when parallelism or context isolation is worth the cost — a subagent carries its own system prompt and tool schemas. Prefer spawning a subagent when:\n- the task is open-ended and you would otherwise need to read many files yourself (use Explore to keep that output out of the main context);\n- two or more independent multi-step tracks can run in parallel — call multiple Agent tools in one response;\n- a self-contained write/refactor/investigation would drown the main conversation in intermediate reads.\n\nDo NOT delegate routine coding you can finish with a few Read/Grep/Glob/Edit calls (one-line fix, known-file tweak, typo, single-file change). Multiple Agent calls in one response run concurrently. With `run_in_background=true` the agent runs in the background and its final result is injected into the conversation when ready; with `false` (default) the call blocks until the subagent finishes.\n\nIf a subagent stops early (you interrupt it, it hits its turn limit, or it fails), what you get back is a handoff rather than a bare error: its last stated position, the files it read and modified, commands it ran, and the errors it hit. That is enough to resume the work without replaying its history — decide explicitly whether to finish it yourself, spawn a fresh agent seeded with that position, or report the blockage. Do not restart from scratch when the handoff already tells you where it stopped.";

/// computer-use 工具描述：作为 Anthropic 原生工具（`native` 字段非空）注册，
/// 实际发给模型的 schema 由 Anthropic 内置，不使用这里的 description/
/// input_schema；两者仅供本地工具列表/详情展示（如 `/tools`、TUI 面板）使用。
pub const COMPUTER: &str = "Foreground compatibility computer-use tool. Read-only screenshots/zoom are available, but mutating actions synthesize global mouse/keyboard input and are disabled by default in v0.2.5. Prefer `window_capture` + `app_computer`, which bind actions to a stable window and do not move the user's pointer or activate an app. The action schema is built into the model by Anthropic; this description is for local display only and is not sent to the model.";

/// computer-use 工具描述模板（custom 工具模式，`{width}`/`{height}` 由
/// `computer_custom_description()` 在运行时替换为实际下采样目标分辨率）。
///
/// 这段文字**会**发给模型，且是模型理解该工具调用约定的唯一来源——不像
/// Anthropic 原生 computer 工具那样有 Claude 训练时习得的隐式调用约定兜底
/// （第三方 Anthropic 协议兼容端点，如 MiniMax/GLM/Kimi，说的是 Anthropic
/// 协议但没有这层训练），因此必须完整列出每个 action 需要哪些字段、坐标
/// 系是什么、以及"先截图再行动、行动后再截图核实"的基本工作流，不能依赖
/// 模型自行猜测。第三方模型在全屏未 zoom 截图上编造"读到"的诊断文字/配置值
/// 是已发生过的真实故障（把画面里另一个终端窗口的文字脑补成本次工具失败的
/// 原因，还编出了根本不存在的措辞），因此显式禁止"报告未经工具结果或 zoom
/// 裁剪证实的内容"；`computer` 不绑定窗口、作用于当前最前台窗口，因此切到
/// 它之前必须先把目标 App 切到最前台，否则会点到/截到叠在上面的其它窗口
/// （包括模型自己所在的终端）。
const COMPUTER_CUSTOM_TEMPLATE: &str = "LEGACY FOREGROUND COMPATIBILITY TOOL. Prefer `window_capture` + `app_computer`: those tools bind actions to a stable application window and do not move the user's pointer or activate an app. This tool takes full-desktop screenshots and, for mutations, synthesizes GLOBAL mouse/keyboard input. Foreground mutation is disabled by default and may return `requires_foreground_takeover`; never retry that error automatically and never treat it as permission to fall back from `app_computer`.\n\nScreenshots are returned at {width}x{height} pixels — every coordinate you pass (`coordinate`/`start_coordinate`/`region`) MUST be within that space and is rescaled to the real display. A mutation requires a foreground observation established by a prior `screenshot`; that observation stays valid across multiple mutations (e.g. click a field, then `type` into it) as long as the focused window genuinely hasn't changed — it does NOT need to be refreshed before every single action. Take a new `screenshot` only after `target_changed`, or after roughly 20 actions (you'll be told to). Exact external-input monitoring gives the human absolute priority; stop on `target_changed`, `user_active`, `preempted_by_user`, `input_monitor_unavailable`, or `screen_locked`. Do not retry any of those results automatically.\n\nThe full-desktop screenshot is downscaled. Before reading precise small text, numbers, or anything that looks like configuration/diagnostic output, call `zoom` on the region instead of guessing — never report a value, error code, or file content as fact unless you actually read it in a tool result or a zoomed crop; say so plainly if it stays illegible instead of inventing plausible text. This tool has no target window: every action hits whatever is actually frontmost, so before clicking, dragging, or zooming on a specific app, first confirm that app is the frontmost window (re-activate it with Bash, e.g. `open -a \"App Name\"`) — an overlapping window, including your own terminal, is what gets hit otherwise. To open an application, use Bash and then observe it. App launch is an ordinary shell command and uses the same approval as any other Bash command. Reading the user's own on-screen messages/documents is an ordinary screenshot task and needs no application API.\n\nActions:\n- `screenshot`: capture the desktop and (re)establish the foreground observation later mutations are validated against.\n- `zoom`: high-fidelity crop; requires `region: [x0, y0, x1, y1]`.\n- `cursor_position`: report the global cursor in the {width}x{height} space.\n- `wait`: pause; optional `duration` (default 1, max 5 seconds).\n- `mouse_move`: global pointer move; requires `coordinate`.\n- `left_click` / `right_click` / `middle_click` / `double_click`: global click; optional `coordinate`, optional modifier combo in `text`.\n- `left_click_drag`: global drag; requires end `coordinate`, optional `start_coordinate`.\n- `key`: global key combo in `text`.\n- `type`: global text in `text`, sent in small preemptible chunks.\n- `scroll`: global scroll; requires `scroll_direction`, optional `coordinate` and `scroll_amount`.";

/// 按当前截图目标分辨率渲染 [`COMPUTER_CUSTOM_TEMPLATE`]。
pub fn computer_custom_description(target_width: u32, target_height: u32) -> String {
    COMPUTER_CUSTOM_TEMPLATE
        .replace("{width}", &target_width.to_string())
        .replace("{height}", &target_height.to_string())
}

// ── schema 字段描述（各工具 input_schema 里复用的英文文案）──────────────────

pub const FIELD_BASH_COMMAND: &str = "The shell command to execute";
pub const FIELD_BASH_TIMEOUT: &str = "Timeout in seconds (default 120, max 600)";
pub const FIELD_BASH_DESCRIPTION: &str =
    "One short sentence describing what this command does, shown to the user";
pub const FIELD_FILE_PATH: &str =
    "Path to the file (absolute preferred; relative resolves against the working directory)";
pub const FIELD_READ_OFFSET: &str = "Line number to start reading from (0-based)";
pub const FIELD_READ_LIMIT: &str = "Maximum number of lines to read";
pub const FIELD_WRITE_CONTENT: &str = "Full content to write to the file";
pub const FIELD_EDIT_OLD: &str =
    "Exact text to replace — must match the file content byte-for-byte, including indentation";
pub const FIELD_EDIT_NEW: &str = "Replacement text";
pub const FIELD_EDIT_REPLACE_ALL: &str =
    "Replace every occurrence instead of requiring old_string to be unique (default false)";
pub const FIELD_GLOB_PATTERN: &str = "Glob pattern, e.g. \"**/*.rs\" or \"src/**/*.test.ts\"";
pub const FIELD_GLOB_PATH: &str = "Directory to search in (defaults to the working directory)";
pub const FIELD_GREP_PATTERN: &str = "Regular expression to search for";
pub const FIELD_GREP_PATH: &str =
    "File or directory to search in (defaults to the working directory)";
pub const FIELD_WEBFETCH_URL: &str = "The URL to fetch (http/https)";

pub const FIELD_WEBSEARCH_QUERY: &str =
    "The search query. Prefer specific, keyword-rich queries over full sentences.";
pub const FIELD_WEBSEARCH_MAX_RESULTS: &str =
    "Maximum number of results to return (default 5, max 10)";
pub const FIELD_WEBSEARCH_TOPIC: &str =
    "Search index to use. `news` surfaces timely articles, `finance` market data; default `general`. Not supported by every backend — an unsupported value is rejected rather than silently downgraded.";
pub const FIELD_WEBSEARCH_TIME_RANGE: &str =
    "Restrict results to a recency window: day, week, month, or year. Omit to search all time.";
pub const FIELD_WEBSEARCH_INCLUDE_DOMAINS: &str =
    "Only return results from these domains, e.g. [\"docs.rs\", \"rust-lang.org\"]. Use for authoritative sources instead of adding `site:` to the query.";
pub const FIELD_WEBSEARCH_EXCLUDE_DOMAINS: &str =
    "Never return results from these domains. Use to filter out SEO farms or paywalled aggregators.";

/// `ContextRecall` 工具描述（英文常量，不走 i18n —— 模型行为不应随 locale 漂移）。
///
/// 关键是把「什么时候该召回」讲清楚：占位符只保留工具名 / 大小 / 首行，模型必须
/// 自己判断值不值得为这条内容再花一次上下文往返。
pub fn context_recall_description() -> String {
    "Retrieve content that was moved out of the context window to save space. Two sources emit \
a `cas://<hash>` reference you can pass here:\n\
1. Tool results externalized by context editing. The placeholder left in the conversation shows \
which tool produced it, how large it was, its first line, and a `cas://<hash>` reference.\n\
2. A conversation segment removed by compaction. The summary message that replaced it ends with \
a `## Compacted transcript archive` section carrying `cas://<hash>`; recalling it returns the \
exact messages that were summarized away (serialized JSON), so prefer it over re-running tools \
or guessing when a detail is missing from the summary.\n\
Call this tool when you still need the actual content — especially for one-shot commands like \
Bash or WebFetch, whose output cannot be reproduced by re-running them. The placeholder's tool \
name and first line are usually enough to decide whether the full content is still relevant; do \
not recall speculatively, and never invent the content instead of recalling it. Use `offset` to \
page through results that exceed `max_bytes`."
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computer_hint_launches_apps_as_ordinary_bash() {
        let description = computer_custom_description(1280, 720);
        assert!(
            description.contains("ordinary shell command"),
            "{description}"
        );
        assert!(description.contains("same approval"), "{description}");
        assert!(
            !description.contains("run_outside_sandbox"),
            "{description}"
        );
        assert!(!description.contains("OS sandbox"), "{description}");
        assert!(BASH.contains("ordinary command"));
        assert!(!BASH.contains("run_outside_sandbox"));
        assert!(!BASH.contains("OS sandbox"));
    }
}
