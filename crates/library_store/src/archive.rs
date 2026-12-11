//! 記事・素材を `90-archive/` へ移す(詩織Ver7.1)。
//!
//! 置き方は `library/_system/CLAUDE.md` の「アーカイブ」の節と同じ。
//! - `90-archive/` の下に、トップレベルの分類と、プロジェクト名までを再現する。`journal/`・`resource/` などの
//!   サブフォルダ、プロフィールの分類のサブフォルダは掘らない。
//! - 素材は、実体と `.meta` を並べて動かし、`files/` を保つ。
//! - 移した記事・`.meta` は、`status: outdated` にする。
//!
//! 動かさないもの: memory(丸ごと上書きする決まりで、アーカイブしない)、日誌(追記だけ。書き換えも移動もしない)、
//! 手順書(`30-resources/skills/`。版つきの上書きだけ)、`_system/`、すでに `90-archive/` にあるもの。
//!
//! 先に `plan` で何をどこへ動かすかを決め(何も変えない)、`archive` が同じ決め方で実行する。
//! 移す先に同じ名前があるときは、連番を付けず、断る(上書きも、別名も、勝手にしない)。

use crate::fsx::{self, Cond, StoreError};
use crate::layout::Layout;
use crate::notes::{self, split_frontmatter};
use std::path::Path;

/// アーカイブの置き場。
pub const ARCHIVE_DIR: &str = "90-archive";
/// 移したあとの `status`。
pub const ARCHIVED_STATUS: &str = "outdated";

/// 1つのファイルの移動。どちらもlibraryからの相対パス。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    pub from: String,
    pub to: String,
}

/// 何を、どこへ動かすか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// 動かすファイル。記事は1件、素材は実体と `.meta` の2件(実体が無い孤児の `.meta` は1件)。
    pub moves: Vec<Move>,
    /// 移したあとに、索引へ知らせるファイル(記事または `.meta`)。移動先、移動元の順。
    /// 索引は記事をパスで区別するので、移動元も知らせないと、移す前のチャンクが検索に残る。
    pub reindex: Vec<String>,
}

fn invalid(m: impl Into<String>) -> StoreError {
    StoreError::Invalid(m.into())
}

/// `status:` の行を `new_status` にする。無ければ、frontmatterの終わりの前に足す。
/// 改行の形(LF・CRLF)と、先頭のBOMはそのまま保つ。frontmatterが無ければ、そのまま返す。
pub fn set_status(text: &str, new_status: &str) -> String {
    let (bom, rest) = match text.strip_prefix('\u{feff}') {
        Some(r) => ("\u{feff}", r),
        None => ("", text),
    };
    let eol = if rest.starts_with("---\r\n") { "\r\n" } else { "\n" };
    let Some(after_open) = rest.strip_prefix("---\r\n").or_else(|| rest.strip_prefix("---\n")) else {
        return text.to_string();
    };
    let Some(end) = after_open.find("\n---") else {
        return text.to_string();
    };
    // `end` は、閉じの `---` の行の前の改行の位置。CRLFなら、その前の `\r` はyaml部分の末尾に付いている。
    let yaml = &after_open[..end];
    let closing = &after_open[end + 1..]; // `---` から後ろ
    let mut lines: Vec<String> = yaml.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect();
    let new_line = format!("status: {new_status}");
    match lines.iter().position(|l| l.starts_with("status:")) {
        Some(i) => lines[i] = new_line,
        None => lines.push(new_line),
    }
    format!("{bom}---{eol}{}{eol}{closing}", lines.join(eol))
}

/// 移す先(libraryからの相対)を決める。`comps` は、移す記事・`.meta`・実体のパスの各部分。
fn destination(comps: &[&str]) -> Result<String, StoreError> {
    let name = *comps.last().unwrap_or(&"");
    let top = comps[0];
    let tail = &comps[1..comps.len() - 1];
    match top {
        "20-projects" | "10-projects" | "20-areas" => {
            // {top}/{project}/{kind か files}/… 。project名までを再現し、kindのサブフォルダは掘らない。filesは保つ。
            let project = tail.first().ok_or_else(|| invalid(format!("プロジェクトの記事ではありません: {}", comps.join("/"))))?;
            if tail.get(1) == Some(&"files") {
                Ok(format!("{ARCHIVE_DIR}/{top}/{project}/files/{name}"))
            } else {
                Ok(format!("{ARCHIVE_DIR}/{top}/{project}/{name}"))
            }
        }
        "30-resources" => {
            if tail.first() == Some(&"files") {
                Ok(format!("{ARCHIVE_DIR}/30-resources/files/{name}"))
            } else {
                Ok(format!("{ARCHIVE_DIR}/30-resources/{name}"))
            }
        }
        "40-profile" => Ok(format!("{ARCHIVE_DIR}/40-profile/{name}")),
        "00-inbox" => Ok(format!("{ARCHIVE_DIR}/00-inbox/{name}")),
        "10-common" => Err(invalid("全体の日誌・全体用のmemoryは、アーカイブへ移せません")),
        ARCHIVE_DIR => Err(invalid("すでにアーカイブにあります")),
        "_system" => Err(invalid("_system/ は、アーカイブへ移せません")),
        other => Err(invalid(format!("アーカイブへ移せない場所です: {other}/"))),
    }
}

fn exists(root: &Path, rel: &str) -> Result<bool, StoreError> {
    Ok(fsx::resolve(root, rel)?.exists())
}

/// 何を、どこへ動かすかを決める。何も変えない。
/// `rel` は、移したい記事(`.md`)・`.meta`・素材の実体の、libraryからの相対パス。
/// 素材は、どれを指しても、実体と `.meta` の組を動かす。
pub fn plan(root: &Path, _layout: Layout, rel: &str) -> Result<Plan, StoreError> {
    fsx::resolve(root, rel)?;
    let comps: Vec<&str> = rel.split('/').collect();
    if comps.len() < 2 {
        return Err(invalid(format!("フォルダの中のファイルを指定してください: {rel}")));
    }
    if rel.starts_with("30-resources/skills/") {
        return Err(invalid("手順書(30-resources/skills/)は、アーカイブへ移せません。版つきの上書きだけです"));
    }

    // 記事かサイドカーか素材の実体かを分け、説明のある側(記事または `.meta`)と、動かすファイルを決める。
    let name = *comps.last().unwrap();
    let (doc_rel, asset_rel): (String, Option<String>) = if name.ends_with(".md") {
        (rel.to_string(), None)
    } else if let Some(asset) = rel.strip_suffix(".meta") {
        (rel.to_string(), Some(asset.to_string()))
    } else {
        let meta = format!("{rel}.meta");
        if !exists(root, &meta)? {
            return Err(invalid(format!("素材の説明用の.metaがありません: {meta}")));
        }
        (meta, Some(rel.to_string()))
    };

    let (bytes, _) = fsx::read(root, &doc_rel)?;
    let text = String::from_utf8(bytes).map_err(|_| invalid(format!("UTF-8として読めません: {doc_rel}")))?;
    let (fm, _) = split_frontmatter(&text)
        .map_err(|e| invalid(format!("frontmatterを読めないので、移せません: {doc_rel}({e})")))?;
    match fm.sub_kind.as_deref() {
        Some(notes::MEMORY_KIND) => {
            return Err(invalid("memoryは、丸ごと上書きする決まりで、アーカイブへ移せません"));
        }
        Some("journal") => {
            return Err(invalid("日誌は、追記だけで、書き換えも移動もしません"));
        }
        _ => {}
    }

    let mut moves = Vec::new();
    let doc_comps: Vec<&str> = doc_rel.split('/').collect();
    let doc_dest = destination(&doc_comps)?;
    moves.push(Move { from: doc_rel.clone(), to: doc_dest.clone() });
    if let Some(asset) = &asset_rel {
        if exists(root, asset)? {
            let a_comps: Vec<&str> = asset.split('/').collect();
            moves.push(Move { from: asset.clone(), to: destination(&a_comps)? });
        }
    }
    for m in &moves {
        if exists(root, &m.to)? {
            return Err(StoreError::Exists(m.to.clone()));
        }
    }
    Ok(Plan { moves, reindex: vec![doc_dest, doc_rel] })
}

/// 動かす。途中で失敗したときは、できるだけ元に戻し、元のファイルを残す。
pub fn archive(root: &Path, layout: Layout, rel: &str) -> Result<Plan, StoreError> {
    let p = plan(root, layout, rel)?;
    let doc = &p.moves[0];
    let (bytes, rev) = fsx::read(root, &doc.from)?;
    let text = String::from_utf8(bytes).map_err(|_| invalid(format!("UTF-8として読めません: {}", doc.from)))?;
    let updated = set_status(&text, ARCHIVED_STATUS);

    // 素材の実体は、先にコピーして、中身が同じことを確かめる(元は、最後まで消さない)。
    let mut copied_asset: Option<String> = None;
    if let Some(asset) = p.moves.get(1) {
        let (src, dest) = (fsx::resolve(root, &asset.from)?, fsx::resolve(root, &asset.to)?);
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).map_err(|e| StoreError::Io(format!("フォルダの作成に失敗: {} ({e})", dir.display())))?;
        }
        std::fs::copy(&src, &dest).map_err(|e| StoreError::Io(format!("素材のコピーに失敗: {} ({e})", asset.from)))?;
        let (a, b) = (crate::assets::sha256_of(&src), crate::assets::sha256_of(&dest));
        match (a, b) {
            (Ok(a), Ok(b)) if a == b => copied_asset = Some(asset.to.clone()),
            _ => {
                let _ = std::fs::remove_file(&dest);
                return Err(StoreError::Io(format!("素材のコピーの照合が合いません。元は残しました: {}", asset.from)));
            }
        }
    }
    let rollback = |root: &Path, copied: &Option<String>| {
        if let Some(a) = copied {
            let _ = fsx::remove(root, a, None);
        }
    };

    // 説明のある側(記事・`.meta`)を、status を書き換えて移す。
    if let Err(e) = fsx::write(root, &doc.to, updated.as_bytes(), Cond::CreateNew) {
        rollback(root, &copied_asset);
        return Err(e);
    }
    // 元を、読んだ版のときだけ消す。違えば(その間に書き換えられた)、動かしたものを戻して断る。
    if let Err(e) = fsx::remove(root, &doc.from, Some(&rev)) {
        let _ = fsx::remove(root, &doc.to, None);
        rollback(root, &copied_asset);
        return Err(e);
    }
    // 素材の実体の元を消す。ここで失敗しても、移動先はそろっているので、そのことを伝える。
    if let Some(asset) = p.moves.get(1) {
        let src = fsx::resolve(root, &asset.from)?;
        if let Err(e) = std::fs::remove_file(&src) {
            return Err(StoreError::Io(format!(
                "素材はアーカイブへ移せましたが、元の実体を消せませんでした: {} ({e})",
                asset.from
            )));
        }
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Dir(PathBuf);
    impl Dir {
        fn new(tag: &str) -> Dir {
            let p = std::env::temp_dir().join(format!("library_store-archive-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
        fn put(&self, rel: &str, content: &str) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }
        fn read(&self, rel: &str) -> String {
            std::fs::read_to_string(self.0.join(rel)).unwrap()
        }
        fn has(&self, rel: &str) -> bool {
            self.0.join(rel).exists()
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn article(kind: &str, status: &str) -> String {
        format!("---\ntitle: 題\ntype: project\nkind: {kind}\nproject: p\ntags:\n- t\nstatus: {status}\n---\n\n本文\n")
    }

    #[test]
    fn statusの書き換えは改行とbomと他の行を保つ() {
        let lf = "---\ntitle: a\nstatus: new\ntags: [x]\n---\n\n本文\n";
        assert_eq!(set_status(lf, "outdated"), "---\ntitle: a\nstatus: outdated\ntags: [x]\n---\n\n本文\n");
        let crlf = "---\r\ntitle: a\r\nstatus: new\r\n---\r\n\r\n本文\r\n";
        assert_eq!(set_status(crlf, "outdated"), "---\r\ntitle: a\r\nstatus: outdated\r\n---\r\n\r\n本文\r\n");
        let bom = "\u{feff}---\ntitle: a\nstatus: \"new\"\n---\n本文\n";
        assert_eq!(set_status(bom, "outdated"), "\u{feff}---\ntitle: a\nstatus: outdated\n---\n本文\n");
        // statusの行が無ければ、frontmatterの終わりの前に足す
        let none = "---\ntitle: a\n---\n本文\n";
        assert_eq!(set_status(none, "outdated"), "---\ntitle: a\nstatus: outdated\n---\n本文\n");
        // 本文の中の `status:` には触らない
        let body = "---\ntitle: a\nstatus: new\n---\nstatus: new\n";
        assert_eq!(set_status(body, "outdated"), "---\ntitle: a\nstatus: outdated\n---\nstatus: new\n");
        // frontmatterが無ければ、そのまま
        assert_eq!(set_status("本文だけ\n", "outdated"), "本文だけ\n");
    }

    #[test]
    fn プロジェクトの記事は_kindを掘らずprojectまでを再現して移る() {
        let d = Dir::new("md");
        d.put("20-projects/p/resource/a.md", &article("resource", "new"));
        let p = archive(&d.0, Layout::V7, "20-projects/p/resource/a.md").unwrap();
        assert_eq!(p.moves, vec![Move { from: "20-projects/p/resource/a.md".into(), to: "90-archive/20-projects/p/a.md".into() }]);
        assert_eq!(p.reindex, vec!["90-archive/20-projects/p/a.md", "20-projects/p/resource/a.md"]);
        assert!(!d.has("20-projects/p/resource/a.md"));
        let moved = d.read("90-archive/20-projects/p/a.md");
        assert!(moved.contains("status: outdated"), "{moved}");
        assert!(moved.ends_with("\n本文\n"));
        assert!(!moved.contains("status: new"));
    }

    #[test]
    fn 素材は実体と_metaを並べてfilesを保って移る() {
        let d = Dir::new("asset");
        d.put("20-projects/p/files/x.zip", "ZIPの中身");
        d.put("20-projects/p/files/x.zip.meta", "---\ntitle: 素材\ntype: project\nproject: p\ntags:\n- t\nstatus: new\nsha256: abc\n---\n\n説明\n");
        // 実体を指しても、組で動く
        let p = archive(&d.0, Layout::V7, "20-projects/p/files/x.zip").unwrap();
        assert_eq!(p.moves.len(), 2);
        // 実体を指しても、索引へ知らせるのは `.meta` の方
        assert_eq!(p.reindex, vec!["90-archive/20-projects/p/files/x.zip.meta", "20-projects/p/files/x.zip.meta"]);
        assert_eq!(d.read("90-archive/20-projects/p/files/x.zip"), "ZIPの中身");
        assert!(d.read("90-archive/20-projects/p/files/x.zip.meta").contains("status: outdated"));
        assert!(d.read("90-archive/20-projects/p/files/x.zip.meta").contains("sha256: abc"));
        assert!(!d.has("20-projects/p/files/x.zip") && !d.has("20-projects/p/files/x.zip.meta"));
    }

    #[test]
    fn 実体の無い孤児の_metaも移る() {
        let d = Dir::new("orphan");
        d.put("30-resources/files/y.pdf.meta", "---\ntitle: 孤児\ntype: resource\ntags:\n- t\nstatus: new\n---\n説明\n");
        let p = archive(&d.0, Layout::V7, "30-resources/files/y.pdf.meta").unwrap();
        assert_eq!(p.moves.len(), 1);
        assert!(d.has("90-archive/30-resources/files/y.pdf.meta"));
    }

    #[test]
    fn 分類ごとの移動先() {
        let d = Dir::new("map");
        let a = |kind: &str| format!("---\ntitle: 題\ntype: {kind}\ntags:\n- t\nstatus: new\n---\n本文\n");
        d.put("30-resources/r.md", &a("resource"));
        d.put("40-profile/values/v.md", &a("profile"));
        d.put("00-inbox/i.md", &a("resource"));
        d.put("10-projects/q/resource/o.md", &article("resource", "new"));
        for (from, to) in [
            ("30-resources/r.md", "90-archive/30-resources/r.md"),
            ("40-profile/values/v.md", "90-archive/40-profile/v.md"),
            ("00-inbox/i.md", "90-archive/00-inbox/i.md"),
            ("10-projects/q/resource/o.md", "90-archive/10-projects/q/o.md"),
        ] {
            assert_eq!(plan(&d.0, Layout::Legacy, from).unwrap().moves[0].to, to);
        }
    }

    #[test]
    fn 計画は何も変えない() {
        let d = Dir::new("plan");
        d.put("20-projects/p/resource/a.md", &article("resource", "new"));
        plan(&d.0, Layout::V7, "20-projects/p/resource/a.md").unwrap();
        assert!(d.has("20-projects/p/resource/a.md"));
        assert!(!d.has("90-archive"));
        assert!(d.read("20-projects/p/resource/a.md").contains("status: new"));
    }

    #[test]
    fn memoryと日誌と手順書と_systemとアーカイブ済みは移せない() {
        let d = Dir::new("deny");
        d.put("20-projects/p/memory.md", &article("memory", "new"));
        d.put("20-projects/p/journal/2026-12-02.md", &article("journal", "new"));
        d.put("30-resources/skills/work-start.md", &article("resource", "new"));
        d.put("_system/projects.yaml", "x: 1\n");
        d.put("10-common/memory-global.md", &article("memory", "new"));
        d.put("90-archive/20-projects/p/a.md", &article("resource", "outdated"));
        for rel in [
            "20-projects/p/memory.md",
            "20-projects/p/journal/2026-12-02.md",
            "30-resources/skills/work-start.md",
            "_system/projects.yaml",
            "10-common/memory-global.md",
            "90-archive/20-projects/p/a.md",
        ] {
            assert!(matches!(plan(&d.0, Layout::V7, rel), Err(StoreError::Invalid(_)) | Err(StoreError::NotFound(_))), "移せてしまう: {rel}");
            assert!(d.has(rel), "元が消えた: {rel}");
        }
    }

    #[test]
    fn 移す先に同じ名前があれば断り元も先も変えない() {
        let d = Dir::new("exists");
        d.put("20-projects/p/resource/a.md", &article("resource", "new"));
        d.put("90-archive/20-projects/p/a.md", "先の中身");
        assert_eq!(
            archive(&d.0, Layout::V7, "20-projects/p/resource/a.md"),
            Err(StoreError::Exists("90-archive/20-projects/p/a.md".into()))
        );
        assert!(d.read("20-projects/p/resource/a.md").contains("status: new"));
        assert_eq!(d.read("90-archive/20-projects/p/a.md"), "先の中身");
    }

    #[test]
    fn 素材の移動先に実体だけ同名があっても断る() {
        let d = Dir::new("exists-asset");
        d.put("20-projects/p/files/x.zip", "元");
        d.put("20-projects/p/files/x.zip.meta", "---\ntitle: 素材\ntype: project\nproject: p\ntags:\n- t\nstatus: new\n---\n説明\n");
        d.put("90-archive/20-projects/p/files/x.zip", "先");
        assert!(matches!(archive(&d.0, Layout::V7, "20-projects/p/files/x.zip.meta"), Err(StoreError::Exists(_))));
        assert!(d.has("20-projects/p/files/x.zip") && d.has("20-projects/p/files/x.zip.meta"));
        assert!(!d.has("90-archive/20-projects/p/files/x.zip.meta"));
    }

    #[test]
    fn 説明用の_metaが無い素材の実体は移せない() {
        let d = Dir::new("nometa");
        d.put("20-projects/p/files/x.zip", "元");
        assert!(matches!(plan(&d.0, Layout::V7, "20-projects/p/files/x.zip"), Err(StoreError::Invalid(_))));
    }

    #[test]
    fn 無いファイルとパスの不正は断る() {
        let d = Dir::new("bad");
        assert!(matches!(plan(&d.0, Layout::V7, "20-projects/p/resource/nothing.md"), Err(StoreError::NotFound(_))));
        for bad in ["", "..", "../x.md", "20-projects/../x.md", "/etc/passwd", "a.md"] {
            assert!(plan(&d.0, Layout::V7, bad).is_err(), "通った: {bad:?}");
        }
    }

    #[test]
    fn frontmatterの無い記事は移さない() {
        let d = Dir::new("nofm");
        d.put("30-resources/n.md", "本文だけ\n");
        assert!(matches!(plan(&d.0, Layout::V7, "30-resources/n.md"), Err(StoreError::Invalid(_))));
    }
}
