use anyhow::Result;
use clap::Subcommand;
use std::path::Path;
use wyj_core::{MemoryV3Store, MemoryWriteRequest};

#[derive(Subcommand, Debug)]
pub enum MemoryCommand {
    /// 查看当前项目实际生效的 Memory v3 状态、作用域和耐久队列。
    Status {
        #[arg(long)]
        json: bool,
    },
    /// 使用与 Agent 相同的中文 n-gram、实体和 BM25 风格索引检索。
    Search {
        query: String,
        #[arg(long)]
        recent_context: Option<String>,
        #[arg(long, default_value_t = 8)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// 在历史会话的原始 transcript 里检索：claim 层提取漏掉时的回溯入口。
    ///
    /// 与 `search` 互补——`search` 查模型提取出的 claim，本命令查原始对话原文
    /// （含当时的工具调用参数与报错）。默认只看当前项目（git 仓库根）的会话。
    SearchSessions {
        query: String,
        #[arg(long, default_value_t = 8)]
        limit: usize,
        /// 放开「只看当前项目」的隔离，检索全部本地会话。
        #[arg(long)]
        all_projects: bool,
        #[arg(long)]
        json: bool,
    },
    /// 写入一条完整 MemoryWriteRequest JSON；用于迁移、审计和自动化。
    Write {
        #[arg(long)]
        record: String,
    },
    /// 撤销错误记忆；保留历史，并恢复它 supersede 的上一条状态。
    Forget {
        id: String,
        #[arg(long, default_value = "CLI undo")]
        reason: String,
    },
    /// 把 v2 的 `.md` 记忆导入 v3（M-H3：此前迁移路径只存在于注释里，
    /// 升级用户的 v2 记忆在 v3 正常启动时既不迁移也不可达）。
    /// 以 Legacy 来源、Project 作用域写入；重复执行靠 upsert 的
    /// kind+标题+正文逐字去重收敛，不会越导越多。
    Import {
        #[arg(long)]
        json: bool,
    },
    /// 清空整个 Memory v3 库（Global + Project claims、jobs、audit），旧数据
    /// 移到 backups/<ts>/，`rejected_history.json` 保留。破坏性批操作，
    /// 必须显式 `--yes` 才执行；不带 `--yes` 直接 hard-bail。
    ClearAll {
        #[arg(long)]
        yes: bool,
    },
}

pub fn run(command: MemoryCommand, cwd: &Path, enabled: bool, storage_scope: &str) -> Result<()> {
    let base = wyj_config::config_dir()?;
    // 记忆的项目层与会话同 scope：`storage.scope = "project"` 时读
    // `<git-root>/.wyj-code/local/` 下那份，否则 TUI 写在项目内、CLI 读 home，
    // 表现为「记忆突然空了」。
    let (state_roots, _) =
        wyj_config::layout::resolve_project_state_roots(storage_scope, &base, cwd);
    let store = MemoryV3Store::with_roots_and_legacy(
        &wyj_config::layout::memory_v3_root(&base),
        &state_roots.memory_projects,
        Some(&wyj_config::layout::memory_v3_root(&base).join("projects")),
        cwd,
    )?;
    store.set_enabled(enabled);
    match command {
        MemoryCommand::Status { json } => {
            let status = store.status()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!("Memory v3: {}", if status.enabled { "on" } else { "off" });
                println!("project: {}", status.project_root);
                println!("project_key: {}", status.project_key);
                println!(
                    "records: {} active, {} superseded, {} expired",
                    status.active_records, status.superseded_records, status.expired_records
                );
                println!(
                    "jobs: {} pending, {} failed",
                    status.pending_jobs, status.failed_jobs
                );
                // M-H3: 未迁移的 v2 记忆要显式报出来，不能静默不可达。
                let legacy_count = wyj_core::MemoryStore::new(&base, cwd)
                    .map(|legacy| legacy.list_items().len())
                    .unwrap_or(0);
                if legacy_count > 0 {
                    println!(
                        "legacy v2 memories: {legacy_count} not migrated (run `wyj-code memory import`)"
                    );
                }
            }
        }
        MemoryCommand::Import { json } => {
            let legacy = wyj_core::MemoryStore::new(&base, cwd)?;
            let items = legacy.list_items();
            let mut imported = 0usize;
            let mut failed = 0usize;
            for item in &items {
                let kind = match item.kind.as_str() {
                    "user" | "feedback" => wyj_core::MemoryClaimKind::Preference,
                    "reference" => wyj_core::MemoryClaimKind::Reference,
                    "tool" => wyj_core::MemoryClaimKind::Workflow,
                    _ => wyj_core::MemoryClaimKind::Fact,
                };
                let title = if item.description.trim().is_empty() {
                    item.name.clone()
                } else {
                    item.description.clone()
                };
                let request = MemoryWriteRequest {
                    kind,
                    scope: wyj_core::MemoryClaimScope::Project,
                    title,
                    content: item.body.clone(),
                    entities: Vec::new(),
                    tags: vec!["legacy-import".to_string()],
                    source: wyj_core::MemorySource {
                        kind: wyj_core::MemorySourceKind::Legacy,
                        locator: format!("memory-v2:{}", item.file_name),
                        observed_at: None,
                    },
                    evidence: Vec::new(),
                    confidence: 0.8,
                    expires_at: None,
                    supersedes: None,
                    task_status: None,
                    task_steps: Vec::new(),
                    blocked_reason: None,
                };
                match store.upsert(request) {
                    Ok(_) => imported += 1,
                    Err(error) => {
                        failed += 1;
                        eprintln!("import {} failed: {error}", item.file_name);
                    }
                }
            }
            if json {
                println!(
                    "{}",
                    serde_json::json!({"found": items.len(), "imported": imported, "failed": failed})
                );
            } else {
                println!(
                    "legacy v2 memories: {} found, {} imported, {} failed",
                    items.len(),
                    imported,
                    failed
                );
            }
        }
        MemoryCommand::Search {
            query,
            recent_context,
            limit,
            json,
        } => {
            let hits = store.search(&query, recent_context.as_deref(), Some(limit))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&hits)?);
            } else if hits.is_empty() {
                println!("No matching memory claims.");
            } else {
                for hit in hits {
                    println!(
                        "{:.2}  {}  {:?}/{:?}  {}\n  {}\n  source={:?}: {} observed={}",
                        hit.score,
                        hit.record.id,
                        hit.record.scope,
                        hit.record.kind,
                        hit.record.title,
                        hit.record.content.replace('\n', " "),
                        hit.record.source.kind,
                        hit.record.source.locator,
                        hit.record
                            .source
                            .observed_at
                            .as_deref()
                            .unwrap_or("unknown")
                    );
                }
            }
        }
        MemoryCommand::SearchSessions {
            query,
            limit,
            all_projects,
            json,
        } => {
            // `search`（不带项目过滤）走 `list_all`，会扫遍所有项目目录 +
            // 根目录下的旧平铺文件；`search_for_project` 则只留在当前项目。
            // 两者都用 `for_project` 构造的 store，避免单目录模式看不到项目子目录。
            //
            // 会话根同样要跟随 `storage.scope`：选 project 时 transcript 在
            // 工作副本里，用 home 根会检索到空集。
            let (sessions_root, _, _) =
                wyj_config::layout::resolve_runtime_roots(storage_scope, &base, cwd);
            let sessions = wyj_core::SessionStore::for_project(sessions_root, cwd)?;
            let hits = if all_projects {
                sessions.search(&query, limit)?
            } else {
                sessions.search_for_project(cwd, &query, limit)?
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&hits)?);
            } else if hits.is_empty() {
                println!("No matching messages in past sessions.");
            } else {
                for hit in hits {
                    println!(
                        "{:.2}  [{}] {}  #{} ({})\n  {}",
                        hit.score,
                        hit.session_id,
                        hit.title,
                        hit.message_index,
                        hit.role,
                        hit.snippet.replace('\n', " ")
                    );
                }
            }
        }
        MemoryCommand::Write { record } => {
            let request: MemoryWriteRequest = serde_json::from_str(&record)?;
            println!("{}", serde_json::to_string_pretty(&store.upsert(request)?)?);
        }
        MemoryCommand::Forget { id, reason } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&store.forget(&id, &reason)?)?
            );
        }
        MemoryCommand::ClearAll { yes } => {
            if !yes {
                anyhow::bail!("clear-all 是破坏性批操作；请明确加 `--yes` 二次确认。");
            }
            let report = store.clear_all()?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            println!("\n已备份到 {}", report.backup_dir.display());
            if report.rejected_history_preserved {
                println!("rejected_history.json 已保留，background 提议仍尊重用户曾拒绝的指纹。");
            }
        }
    }
    Ok(())
}
