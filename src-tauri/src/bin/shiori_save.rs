//! 詩織Ver2.0(セカンドブレイン化)の保存CLI(設計指示書v3、7章)。
//!
//! Claude Codeはlibrary/へ直接ファイル操作で書き込めるが、配置先フォルダの
//! 判定・タグ/プロジェクトの正規化はLLMの裁量に任せず、このCLIが決定的な
//! ロジックとして担う(library/_system/CLAUDE.mdの配置ルールをそのまま実装)。
//!
//! 使用法: `shiori-save <mdファイルのパス>`
//!         `shiori-save [--copy] <素材>.meta`(素材ファイルの取り込み、詩織Ver3.5)
//!         `shiori-save [--expect-updated <updated>] <memory.md>`(共通記憶MD、詩織Ver4.1)
//!         `shiori-save <type: knowledgeの記事>`(知識の棚、詩織Ver5.0候補。保存先はlibrary/ではなくknowledge/)
//!         `shiori-save --journal --project <名前> [--ai <名前>] [--summary "1行"] <節の本文.md>`(日誌への追記、詩織Ver7.0。サーバーにつないでいるときだけ)
//!         `shiori-save --archive <library/…のパス> [--dry-run]`(記事・素材を90-archive/へ移す。詩織Ver7.1。サーバーにつないでいるときだけ)
//!         `shiori-save --doc-get <path> --out <作業用のファイル>`(手順書・規約を読む。本文を書き出し、版 rev を表示する。詩織Ver7.0)
//!         `shiori-save --doc <path> [--expect-rev <読んだrev>] <作業用のファイル>`(手順書・規約を書く。上書きは、読んだ版のときだけ。旧版は退避される)
//!
//! `data/server.json` があれば、内容をサーバー(shiori-server)へ送って保存する(詩織Ver7.0)。無ければ、いままでどおり手元で保存する。
//! 対象ファイルにはfrontmatter(title/type/tags/project/author)が付与済みで
//! あることを前提とする。実行後、対象ファイルはlibrary/配下の決定先へ
//! 移動される(コピーではなく移動、元の場所には残らない)。frontmatterが
//! 不備な場合も保存自体は諦めず、00-inbox/へreasonフィールド付きで置く。
//!
//! 素材(zip・png・pdf等)は、同名に`.meta`を付けたサイドカー(frontmatter+本文)
//! とペアで置き、`.meta`を指定して取り込む。素材は`files/`へ移動(コピー→SHA-256
//! 照合→原本削除)する。mdと違い、不備があっても00-inbox/へ逃がさずエラーにする
//! (素材だけがinboxに置かれると、実体と説明の対応が崩れるため)。

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};

use library_store::assets;
use shiori_client::{encode_component, Client};
use library_store::fsx;
use library_store::notes::{self, split_frontmatter, Frontmatter};
use library_store::shelf;
use shiori_folio_lib::shiori_log;
use shiori_folio_lib::{library_root, load_search_backend_config, project_root, rag_client, shelf_root};

fn main() -> Result<()> {
    let root = project_root();
    shiori_log::init(
        &root.join("data").join("logs"),
        shiori_log::LogKind::Save,
        &shiori_log::LogSettings::from_config(&root),
    );
    let args: Vec<String> = std::env::args().skip(1).collect();
    shiori_log::info("SAVE", "始めた", &[("引数", &args.join(" "))]);
    let outcome = run();
    if let Err(e) = &outcome {
        shiori_log::error("SAVE", "失敗した", &[("理由", &format!("{e:#}"))]);
    }
    outcome
}

/// 保存の結果を標準出力にJSONで出し、ログにも残す。
fn print_result(route: &str, result: &serde_json::Value) -> Result<()> {
    let dest = result.get("destination").and_then(|v| v.as_str()).unwrap_or("");
    shiori_log::info("SAVE", "保存した", &[("種類", &route), ("先", &dest)]);
    println!("{}", serde_json::to_string_pretty(result)?);
    Ok(())
}

fn run() -> Result<()> {
    let mut copy_mode = false;
    let mut expect_updated = None;
    let mut source_arg = None;
    let mut journal = false;
    let (mut journal_project, mut journal_ai, mut journal_summary) = (None, None, None);
    // 手順書・規約の更新(詩織Ver7.0): --doc-get <path> --out <ファイル> / --doc <path> [--expect-rev <版>] <ファイル>
    let (mut doc_get, mut doc_put, mut doc_out, mut expect_rev) = (None, None, None, None);
    // アーカイブへの移動(詩織Ver7.1): --archive <library/…のパス> [--dry-run]
    let (mut archive_path, mut dry_run) = (None, false);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--copy" {
            copy_mode = true;
        } else if arg == "--dry-run" {
            dry_run = true;
        } else if arg == "--archive" {
            archive_path = Some(args.next().ok_or_else(|| anyhow!("--archiveには、移す記事・素材のパス(library/…)が必要です"))?);
        } else if arg == "--doc-get" || arg == "--doc" || arg == "--out" || arg == "--expect-rev" {
            let value = args.next().ok_or_else(|| anyhow!("{arg}には値が必要です"))?;
            match arg.as_str() {
                "--doc-get" => doc_get = Some(value),
                "--doc" => doc_put = Some(value),
                "--out" => doc_out = Some(value),
                _ => expect_rev = Some(value),
            }
        } else if arg == "--journal" {
            journal = true;
        } else if arg == "--project" || arg == "--ai" || arg == "--summary" {
            let value = args.next().ok_or_else(|| anyhow!("{arg}には値が必要です"))?;
            match arg.as_str() {
                "--project" => journal_project = Some(value),
                "--ai" => journal_ai = Some(value),
                _ => journal_summary = Some(value),
            }
        } else if arg == "--expect-updated" {
            expect_updated = Some(
                args.next()
                    .ok_or_else(|| anyhow!("--expect-updatedには、読んだ時点のupdatedの値が必要です"))?,
            );
        } else if source_arg.is_none() {
            source_arg = Some(arg);
        } else {
            bail!("引数が多すぎます: {arg}");
        }
    }
    // 記事・素材のアーカイブ: サーバーが、決まった規則で90-archive/へ移し、status を outdated にして、索引を合わせる
    if let Some(path) = archive_path {
        if source_arg.is_some() || copy_mode || journal || doc_get.is_some() || doc_put.is_some() {
            bail!("--archiveは、ほかの保存・更新の指定とは一緒に使えません");
        }
        let client = Client::load(&project_root().join("data"), "cli").ok_or_else(|| {
            anyhow!("アーカイブへの移動(--archive)は、サーバーにつないでいるとき(data/server.json があるとき)だけ使えます")
        })?;
        return archive_remote(&client, &path, dry_run);
    }
    if dry_run {
        bail!("--dry-runは、--archiveと一緒に使います");
    }
    // 手順書・規約の読み出し: サーバーの本文を作業用のファイルへ書き、版(rev)を表示する
    if let Some(path) = doc_get {
        let client = Client::load(&project_root().join("data"), "cli").ok_or_else(|| {
            anyhow!("手順書・規約の更新(--doc-get・--doc)は、サーバーにつないでいるとき(data/server.json があるとき)だけ使えます")
        })?;
        let out = doc_out.ok_or_else(|| anyhow!("--doc-getには --out <書き出す作業用のファイル> が必要です"))?;
        return doc_get_remote(&client, &path, Path::new(&out));
    }
    if doc_out.is_some() || (expect_rev.is_some() && doc_put.is_none()) {
        bail!("--outは--doc-getと、--expect-revは--docと、一緒に使います");
    }
    let source = source_arg
        .ok_or_else(|| anyhow!("使用法: shiori-save [--copy] <mdファイル または 素材.meta のパス>"))?;
    let source = PathBuf::from(source);
    if !source.is_file() {
        bail!("ファイルが見つかりません: {}", source.display());
    }
    let is_asset_meta = source.extension().and_then(|e| e.to_str()) == Some(assets::ASSET_META_EXT);
    if copy_mode && !is_asset_meta {
        bail!("--copyは素材の.meta取り込み専用です");
    }

    // data/server.json があれば、サーバーへ送る(詩織Ver7.0)。無ければ、いままでどおり手元で保存する。
    let remote = Client::load(&project_root().join("data"), "cli");
    if let Some(path) = doc_put {
        let client = remote.ok_or_else(|| {
            anyhow!("手順書・規約の更新(--doc-get・--doc)は、サーバーにつないでいるとき(data/server.json があるとき)だけ使えます")
        })?;
        return doc_put_remote(&client, &path, &source, expect_rev.as_deref());
    }
    if journal {
        let client = remote.ok_or_else(|| {
            anyhow!("日誌への追記(--journal)は、サーバーにつないでいるとき(data/server.json があるとき)だけ使えます")
        })?;
        let project = journal_project.ok_or_else(|| anyhow!("--journalには --project <名前> が必要です"))?;
        return journal_remote(&client, &source, &project, journal_ai, journal_summary);
    }
    if journal_project.is_some() || journal_ai.is_some() || journal_summary.is_some() {
        bail!("--project・--ai・--summaryは、--journal(日誌への追記)と一緒に使います");
    }
    if let Some(client) = remote {
        return save_remote(&client, &source, expect_updated, copy_mode, is_asset_meta);
    }

    let root = library_root();
    if !root.is_dir() {
        bail!("詩織のSSDが接続されていません(library/が見つかりません)");
    }

    let content = std::fs::read_to_string(&source)
        .with_context(|| format!("{}の読み込みに失敗", source.display()))?;
    let (mut fm, body) = split_frontmatter(&content)?;

    // dateは常にCLI実行時刻で上書きする(Claude Codeが書いた値があっても
    // 信用しない。理由はFrontmatter構造体のコメント参照)。
    fm.date = Some(chrono::Local::now().to_rfc3339());

    if is_asset_meta {
        return save_asset(&root, &source, fm, &body, copy_mode);
    }

    // 共通記憶MDは、固定の保存先への丸ごと上書き・競合検知・旧版退避という
    // 通常記事と異なる流れを持つため、専用の経路で処理する。
    if fm.sub_kind.as_deref() == Some(notes::MEMORY_KIND) {
        return save_memory(&root, &source, fm, &body, expect_updated);
    }
    if expect_updated.is_some() {
        bail!("--expect-updatedはkind: memoryの更新専用です");
    }

    // 知識の棚の記事は、libraryの配置ルール・タグの台帳を使わず、棚へ置く専用の経路で処理する。
    if fm.kind.as_deref() == Some(shelf::KNOWLEDGE_TYPE) {
        return save_shelf(&source, fm, &body);
    }

    // 記事の規則(タグの正規化・検証・配置先の決定・同名の連番)と書き込みは、library_store::notes。
    let file_name = source
        .file_name()
        .ok_or_else(|| anyhow!("ファイル名の取得に失敗"))?
        .to_string_lossy()
        .to_string();
    let saved = notes::save_article(&root, &file_name, fm, &body)?;
    let dest_path = saved.path;
    let inbox_reason = saved.inbox_reason;
    let newly_pending_tags = saved.newly_pending_tags;
    std::fs::remove_file(&source)
        .with_context(|| format!("移動元{}の削除に失敗", source.display()))?;

    reindex_saved_file(&root, &dest_path);

    let result = serde_json::json!({
        "destination": dest_path.display().to_string(),
        "inbox_reason": inbox_reason,
        "newly_pending_tags": newly_pending_tags,
    });
    print_result("記事", &result)?;
    Ok(())
}

// ---- サーバーへ送る(詩織Ver7.0) ----

/// 内容(素材は実体も)をサーバーへ送って保存する。規則(検証・配置先・衝突の検知)はサーバーが行う。
/// 保存できたら、これまでどおり、手元の原本を消す(`--copy` の素材は残す)。
fn save_remote(
    client: &Client,
    source: &Path,
    expect_updated: Option<String>,
    copy_mode: bool,
    is_asset_meta: bool,
) -> Result<()> {
    let content = std::fs::read_to_string(source)
        .with_context(|| format!("{}の読み込みに失敗", source.display()))?;
    let file_name = source
        .file_name()
        .ok_or_else(|| anyhow!("ファイル名の取得に失敗"))?
        .to_string_lossy()
        .to_string();
    let mut body = serde_json::json!({ "file_name": file_name, "content": content });
    if let Some(updated) = expect_updated {
        body["expect_updated"] = serde_json::json!(updated);
    }

    // 素材は、実体を先に送る(受け取ったサーバーが、SHA-256を照合する)
    let asset_source = is_asset_meta.then(|| source.with_extension(""));
    if let Some(asset) = &asset_source {
        if !asset.is_file() {
            bail!("素材が見つかりません(.metaの隣に同名で置いてください): {}", asset.display());
        }
        let asset_name = asset
            .file_name()
            .ok_or_else(|| anyhow!("素材のファイル名の取得に失敗"))?
            .to_string_lossy()
            .to_string();
        let sha = assets::sha256_of(asset)?;
        client.put_file(&format!("/api/v1/upload?name={}&sha256={sha}", encode_component(&asset_name)), asset)?;
        body["asset_upload"] = serde_json::json!(sha);
    }

    let result = client.post("/api/v1/save", &body)?;

    if !(is_asset_meta && copy_mode) {
        if let Some(asset) = &asset_source {
            std::fs::remove_file(asset).with_context(|| format!("移動元{}の削除に失敗", asset.display()))?;
        }
        std::fs::remove_file(source).with_context(|| format!("移動元{}の削除に失敗", source.display()))?;
    }
    show_server_notes(&result);
    let route = result.get("kind").and_then(|v| v.as_str()).unwrap_or("記事").to_string();
    print_result(&route, &result)
}

/// 手順書・規約を読む。本文を作業用のファイルに書き、版(`rev`)を表示する(上書きのとき、`--expect-rev` に渡す)。
fn doc_get_remote(client: &Client, path: &str, out: &Path) -> Result<()> {
    let doc = client.get(&format!("/api/v1/doc?path={}", encode_component(path)))?;
    let content = doc.get("content").and_then(|c| c.as_str()).ok_or_else(|| anyhow!("本文を取れませんでした"))?;
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("{}を作れません", dir.display()))?;
    }
    std::fs::write(out, content).with_context(|| format!("{}への書き込みに失敗", out.display()))?;
    let result = serde_json::json!({ "path": path, "rev": doc.get("rev"), "out": out.display().to_string() });
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

/// 手順書・規約を書く。`--expect-rev` があれば、読んだ版のときだけ上書き(旧版は退避される)。無ければ新規。
/// 書けたら、これまでどおり、作業用のファイルを消す(次に直すときは、読み直して新しい版を得る)。
fn doc_put_remote(client: &Client, path: &str, source: &Path, expect_rev: Option<&str>) -> Result<()> {
    let content = std::fs::read_to_string(source).with_context(|| format!("{}の読み込みに失敗", source.display()))?;
    let mut body = serde_json::json!({ "path": path, "content": content });
    if let Some(rev) = expect_rev {
        body["expect_rev"] = serde_json::json!(rev);
    }
    let result = client.put("/api/v1/doc", &body)?;
    std::fs::remove_file(source).with_context(|| format!("移動元{}の削除に失敗", source.display()))?;
    let mut shown = result.clone();
    if let Some(o) = shown.as_object_mut() {
        o.insert("destination".into(), serde_json::json!(path));
    }
    print_result("手順書", &shown)
}

/// サーバーの結果にある、書き方の規則の警告と、外した項目の記録を、標準エラーに表示する(保存は済んでいる)。
/// 警告は、文字列(v6.2の上限の警告)または `{id, severity, message, excerpt}`。
fn show_server_notes(result: &serde_json::Value) {
    if let Some(warnings) = result.get("warnings").and_then(|w| w.as_array()) {
        for w in warnings {
            let line = match w.as_str() {
                Some(s) => s.to_string(),
                None => {
                    let id = w.get("id").and_then(|v| v.as_str()).unwrap_or("?");
                    let message = w.get("message").and_then(|v| v.as_str()).unwrap_or("");
                    match w.get("excerpt").and_then(|v| v.as_str()) {
                        Some(e) => format!("[{id}] {message}: {e}"),
                        None => format!("[{id}] {message}"),
                    }
                }
            };
            eprintln!("警告: {line}");
            shiori_log::warn("SAVE", "書き方の警告", &[("内容", &line)]);
        }
    }
    let removed = result.get("removed_items").and_then(|v| v.as_u64()).unwrap_or(0);
    if removed > 0 {
        let to = result.get("removed_recorded_to");
        match to.and_then(|t| t.get("path")).and_then(|p| p.as_str()) {
            Some(path) => eprintln!("memoryから外した{removed}件の項目を、日誌に記録しました: {path}"),
            None => {
                let why = to.and_then(|t| t.get("error")).and_then(|e| e.as_str()).unwrap_or("理由は不明");
                eprintln!("警告: memoryから外した{removed}件の項目を、日誌に記録できませんでした({why})。前の版は退避に残っています");
            }
        }
    }
}

/// 日誌への追記。節の本文(見出しなし)をサーバーへ送る。日付・見出し・全体の日誌の目次は、サーバーが付ける。
fn archive_remote(client: &Client, path: &str, dry_run: bool) -> Result<()> {
    let result = shiori_client::library::archive(client, path, dry_run)?;
    if dry_run {
        shiori_log::info("SAVE", "アーカイブの計画を出した", &[("対象", &path)]);
    } else {
        shiori_log::info("SAVE", "アーカイブへ移した", &[("対象", &path)]);
    }
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

fn journal_remote(
    client: &Client,
    source: &Path,
    project: &str,
    ai: Option<String>,
    summary: Option<String>,
) -> Result<()> {
    let content = std::fs::read_to_string(source)
        .with_context(|| format!("{}の読み込みに失敗", source.display()))?;
    let mut body = serde_json::json!({ "project": project, "content": content });
    if let Some(ai) = ai {
        body["ai"] = serde_json::json!(ai);
    }
    if let Some(summary) = summary {
        body["summary"] = serde_json::json!(summary);
    }
    let result = client.post("/api/v1/journal/append", &body)?;
    std::fs::remove_file(source).with_context(|| format!("移動元{}の削除に失敗", source.display()))?;
    let mut shown = result.clone();
    if let Some(o) = shown.as_object_mut() {
        o.insert("destination".into(), result.get("path").cloned().unwrap_or_default());
    }
    show_server_notes(&result);
    print_result("日誌", &shown)
}

// 書き込み時フック(詩織Ver3.0、データ管理法見直し2-5節)。RAGサーバーが
// すでに起動していれば即座にこのファイルだけre-indexし、検索の都度の
// 全件スキャンを待たず保存直後から検索対象にする。未起動時はここで
// 起動を試みない(起動待ちでCLIの応答を遅らせないため)。次回のRAGサーバー
// 起動時に行われる全件mtimeスキャンが安全網として拾う。
fn reindex_saved_file(root: &Path, dest_path: &Path) {
    let Ok(relative) = dest_path.strip_prefix(root) else {
        return;
    };
    let relative_str = relative.to_string_lossy();
    match load_search_backend_config(&project_root()) {
        Ok(backend) if rag_client::is_running(backend.rag_port) => {
            if let Err(e) = rag_client::reindex_file(backend.rag_port, &relative_str) {
                eprintln!(
                    "警告: 即時re-indexに失敗しました({e})。次回のRAGサーバー起動時に反映されます。"
                );
                shiori_log::warn("SAVE", "即時の索引に失敗した", &[("理由", &e)]);
            }
        }
        Ok(_) => {}
        Err(e) => {
            eprintln!("警告: 検索バックエンド設定の読み込みに失敗しました({e})。");
            shiori_log::warn("SAVE", "検索の設定を読めない", &[("理由", &e)]);
        }
    }
}

// 共通記憶MDを保存する。規則(保存先・競合検知・旧版の退避・上限の警告)と書き込みは
// library_store::notes::save_memory。ここは、元ファイルとの同一確認、元ファイルの削除、
// 索引への反映、結果の出力だけを担う。
fn save_memory(
    root: &Path,
    source: &Path,
    fm: Frontmatter,
    body: &str,
    expect_updated: Option<String>,
) -> Result<()> {
    // 保存先のmemoryそのものを渡されると、新しい内容を書いた直後に元ファイルの削除で消える
    // (save_shelfと同じ確認。何かを書く前に断る)。
    let (rel, _) = notes::memory_target(&fm)?;
    let dest = fsx::resolve(root, &rel)?;
    if is_same_file(source, &dest) {
        bail!(
            "保存先のmemoryそのものは渡せません。作業用の場所へコピーして書き直してから渡してください: {}",
            dest.display()
        );
    }
    let now = chrono::Local::now().to_rfc3339();
    let saved = notes::save_memory(root, fm, body, expect_updated.as_deref(), &now)?;

    std::fs::remove_file(source)
        .with_context(|| format!("移動元{}の削除に失敗", source.display()))?;
    if let Some(e) = &saved.prune_error {
        eprintln!("警告: 古い退避の整理に失敗しました({e})。");
        shiori_log::warn("SAVE", "古い退避の整理に失敗した", &[("理由", e)]);
    }

    let mut warnings = Vec::new();
    if let Some((lines, chars)) = saved.over_limit {
        let w = notes::over_limit_warning(lines, chars);
        eprintln!("警告: {w}");
        shiori_log::warn("SAVE", "memoryが上限を超えた", &[("行", &lines), ("字", &chars)]);
        warnings.push(w);
    }

    reindex_saved_file(root, &saved.path);

    let history_file = match &saved.history_rel {
        Some(h) => Some(fsx::resolve(root, h)?.display().to_string()),
        None => None,
    };
    let result = serde_json::json!({
        "destination": saved.path.display().to_string(),
        "updated": saved.updated,
        "history_file": history_file,
        "inbox_reason": serde_json::Value::Null,
        "newly_pending_tags": saved.newly_pending_tags,
        "warnings": warnings,
    });
    print_result("memory", &result)?;
    Ok(())
}

// ---- 知識の棚(詩織Ver5.0候補) ----

// 同じファイルを指しているか(棚の記事そのものを渡された場合の検出用)。
fn is_same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

// RAGが起動中なら、棚の記事1件だけを即時に索引へ入れる(reindex_saved_fileの棚版)。
fn reindex_shelf_saved_file(file_name: &str) {
    match load_search_backend_config(&project_root()) {
        Ok(backend) if rag_client::is_running(backend.rag_port) => {
            if let Err(e) = rag_client::reindex_shelf_file(backend.rag_port, file_name) {
                eprintln!(
                    "警告: 棚の即時re-indexに失敗しました({e})。次回のRAGサーバー起動時に反映されます。"
                );
                shiori_log::warn("SAVE", "棚の即時の索引に失敗した", &[("理由", &e)]);
            }
        }
        Ok(_) => {}
        Err(e) => {
            eprintln!("警告: 検索バックエンド設定の読み込みに失敗しました({e})。");
            shiori_log::warn("SAVE", "検索の設定を読めない", &[("理由", &e)]);
        }
    }
}

// 知識の棚へ保存する。規則(検証・下書きの扱い・旧版の連番つき退避・dateの引き継ぎ)と書き込みは
// library_store::shelf::save_shelf。ここは、元ファイルとの同一確認、元ファイルの削除、
// 索引への反映、結果の出力だけを担う。
fn save_shelf(source: &Path, fm: Frontmatter, body: &str) -> Result<()> {
    let shelf = shelf_root();
    if !shelf.is_dir() {
        bail!("知識の棚(knowledge/)が見つかりません: {}", shelf.display());
    }
    let file_name = source
        .file_name()
        .ok_or_else(|| anyhow!("ファイル名の取得に失敗"))?
        .to_string_lossy()
        .to_string();
    shelf::check_file_name(&file_name)?;
    let is_draft = fm.status.trim() == shelf::DRAFT_STATUS;
    // 保存先そのものを渡されると、旧版を退避できず、最後の元ファイルの削除で記事が消える。
    let dest = fsx::resolve(&shelf, &shelf::destination_rel(&file_name, is_draft))?;
    if is_same_file(source, &dest) {
        bail!(
            "保存先の記事そのものは渡せません。別の場所(下書きなら_system/drafts/)に書いてから渡してください: {}",
            dest.display()
        );
    }
    let saved = shelf::save_shelf(&shelf, &file_name, fm, body)?;
    std::fs::remove_file(source)
        .with_context(|| format!("移動元{}の削除に失敗", source.display()))?;

    if !saved.draft {
        reindex_shelf_saved_file(&file_name);
    }

    let history_file = match &saved.history_rel {
        Some(h) => Some(fsx::resolve(&shelf, h)?.display().to_string()),
        None => None,
    };
    let result = serde_json::json!({
        "destination": saved.path.display().to_string(),
        "draft": saved.draft,
        "history_file": history_file,
    });
    print_result("棚", &result)?;
    Ok(())
}

// ---- 素材の取り込み(詩織Ver3.5) ----

// 素材を取り込む。規則(秘密情報の名前の拒否・保存先の決定・SHA-256照合つきのコピー・.metaの書き込み)は
// library_store::assets::save_asset。ここは、.metaの隣の実体の確認、原本の削除(--copyでなければ)、
// 索引への反映、結果の出力だけを担う。
fn save_asset(
    root: &Path,
    meta_source: &Path,
    fm: Frontmatter,
    body: &str,
    copy_mode: bool,
) -> Result<()> {
    // 素材は.metaと同じフォルダに、.metaを除いた同名で置かれている前提。
    let asset_source = meta_source.with_extension("");
    if !asset_source.is_file() {
        bail!("素材が見つかりません(.metaの隣に同名で置いてください): {}", asset_source.display());
    }
    let now = chrono::Local::now().to_rfc3339();
    let saved = assets::save_asset(root, &asset_source, fm, body, &now)?;

    if !copy_mode {
        std::fs::remove_file(&asset_source)
            .with_context(|| format!("移動元{}の削除に失敗", asset_source.display()))?;
        std::fs::remove_file(meta_source)
            .with_context(|| format!("移動元{}の削除に失敗", meta_source.display()))?;
    }

    reindex_saved_file(root, &saved.meta_path);

    let result = serde_json::json!({
        "destination": saved.meta_path.display().to_string(),
        "asset_destination": saved.asset_path.display().to_string(),
        "inbox_reason": serde_json::Value::Null,
        "newly_pending_tags": saved.newly_pending_tags,
    });
    print_result("素材", &result)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fm_of(kind: &str, project: Option<&str>) -> Frontmatter {
        Frontmatter {
            kind: Some(kind.to_string()),
            project: project.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn 保存先のmemoryそのものを渡すと何も変えずに断る() {
        let root = std::env::temp_dir().join(format!("shiori-save-memself-{}", std::process::id()));
        let dest = root.join("20-areas").join("shiori").join("memory.md");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let original = "---\ntitle: t\nkind: memory\nupdated: u1\n---\n本文\n";
        std::fs::write(&dest, original).unwrap();
        let fm = Frontmatter {
            title: Some("t".to_string()),
            tags: vec!["詩織".to_string()],
            ..fm_of("area", Some("shiori"))
        };
        let result = save_memory(
            &root,
            &dest,
            fm,
            "新しい本文\n",
            Some("u1".to_string()),
        );
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), original);
        assert!(!root.join("_system").exists(), "旧版の退避も行わない");
        std::fs::remove_dir_all(&root).unwrap();
    }

}
