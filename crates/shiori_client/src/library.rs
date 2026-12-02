//! 蔵書の読み出し(一覧・検索・本文・棚)の窓口への呼び出し。アプリの図書館・棚の画面が使う。
//! 結果は、サーバーが返したJSONのまま返す。パスは、`library/…`・`knowledge/…` の相対パス。

use serde_json::Value;

use crate::{encode_component, Client, ClientError};

type R = Result<Value, ClientError>;

/// 蔵書の一覧。各項目に `preview`(属性と冒頭の文)が付く。
pub fn index(c: &Client) -> R {
    c.get("/api/v1/library-index")
}

/// 図書館の検索。`body` は `{query, limit, offset, filter?, mode?}`。各結果に `preview` が付く。
pub fn search_library(c: &Client, body: &Value) -> R {
    c.post("/api/v1/search/library", body)
}

/// 棚の検索。`body` は `{query, limit, offset, topic?}`。
pub fn search_shelf(c: &Client, body: &Value) -> R {
    c.post("/api/v1/search/shelf", body)
}

/// 記事の本文(`{path, content}`)。一覧の `source_category`・`source` から探す。
pub fn source(c: &Client, category: &str, source: &str) -> R {
    c.get(&format!("/api/v1/source?category={}&source={}", encode_component(category), encode_component(source)))
}

/// 棚の記事の一覧。
pub fn shelf_list(c: &Client) -> R {
    c.get("/api/v1/shelf")
}

/// 棚の記事の本文(`{name, content}`)。
pub fn shelf_doc(c: &Client, name: &str) -> R {
    c.get(&format!("/api/v1/shelf/doc?name={}", encode_component(name)))
}

/// 文書の本文(`{path, content, rev}`)。`path` は `library/…`・`knowledge/…`。
pub fn doc(c: &Client, path: &str) -> R {
    c.get(&format!("/api/v1/doc?path={}", encode_component(path)))
}

/// フォルダの一覧(`{path, entries}`)。
pub fn list(c: &Client, path: &str, limit: usize) -> R {
    c.get(&format!("/api/v1/list?path={}&limit={limit}", encode_component(path)))
}

/// 規約画面の、libraryにある書類の一覧。
pub fn system_docs(c: &Client) -> R {
    c.get("/api/v1/system-docs")
}

/// 規約画面の書類の本文(`{id, content}`)。
pub fn system_doc(c: &Client, id: &str) -> R {
    c.get(&format!("/api/v1/system-docs/read?id={}", encode_component(id)))
}

/// ホームの申し送り(無ければ null)。`{title, project, date, source, sourceCategory, items, fromMemory, todos, notes}`。
pub fn handoff(c: &Client) -> R {
    c.get("/api/v1/handoff")
}

/// サーバーの状態(`storage` に、置き場の空き容量と全体の容量(GB)が入る)。
pub fn status(c: &Client) -> R {
    c.get("/api/v1/status")
}

/// 素材の実体(`library/…`)を、`dest` に受け取る。受け取ったバイト数を返す。
pub fn download_file(c: &Client, path: &str, dest: &std::path::Path) -> Result<u64, ClientError> {
    c.get_to_file(&format!("/api/v1/file?path={}", encode_component(path)), dest)
}

/// 要確認の一覧(`{tags, projects, inbox}`)。
pub fn pending(c: &Client) -> R {
    c.get("/api/v1/pending")
}

/// 要確認の解決。`kind` は `tag`・`project`・`inbox`、`action` は `confirm`・`defer`・`reject`。
pub fn resolve_pending(c: &Client, kind: &str, key: &str, action: &str) -> R {
    c.post(
        &format!(
            "/api/v1/pending/resolve?kind={}&key={}&action={}",
            encode_component(kind),
            encode_component(key),
            encode_component(action)
        ),
        &serde_json::json!({}),
    )
}

/// 記事・素材(`library/…`)を `90-archive/` へ移す。移した記事・`.meta` は `status: outdated` になる。
/// `dry_run` なら、何も変えず、何をどこへ動かすかだけを返す(`{dry_run, moves: [{from, to}], status, indexed}`)。
pub fn archive(c: &Client, path: &str, dry_run: bool) -> R {
    c.post("/api/v1/archive", &serde_json::json!({ "path": path, "dry_run": dry_run }))
}

/// メモを受信箱(`00-inbox/{stem}.md`)に新規作成する。同じ名前があれば `{stem}-2.md`、`-3` … と連番を付ける。
/// 保存したファイル名を返す。サーバーが、保存と同時に索引へ入れる。
pub fn save_inbox_memo(c: &Client, stem: &str, markdown: &str) -> Result<String, ClientError> {
    for n in 1..=50 {
        let name = if n == 1 { format!("{stem}.md") } else { format!("{stem}-{n}.md") };
        let body = serde_json::json!({ "path": format!("library/00-inbox/{name}"), "content": markdown });
        match c.put("/api/v1/doc", &body) {
            Ok(_) => return Ok(name),
            Err(e) if e.is_conflict() => continue,
            Err(e) => return Err(e),
        }
    }
    Err(ClientError::Connect(format!("{stem}の名前が空きませんでした")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn メモは同じ名前があれば連番で受信箱に作る() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr().to_ip().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for mut req in server.incoming_requests() {
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                log.lock().unwrap().push(body.clone());
                // 「m.md」「m-2.md」は既にある
                let taken = body.contains("00-inbox/m.md") || body.contains("00-inbox/m-2.md");
                let code = if taken { 409 } else { 200 };
                let _ = req.respond(tiny_http::Response::from_string("{}").with_status_code(code));
            }
        });
        let c = Client::new(&url, "t", "app");
        assert_eq!(save_inbox_memo(&c, "m", "本文").unwrap(), "m-3.md");
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn 素材はバイト列のままファイルに受け取り断りは理由つきの誤りになる() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr().to_ip().unwrap());
        std::thread::spawn(move || {
            for req in server.incoming_requests() {
                let out = if req.url().contains("none") {
                    tiny_http::Response::from_data(r#"{"detail":"見つかりません"}"#.as_bytes().to_vec()).with_status_code(404)
                } else {
                    tiny_http::Response::from_data(vec![0u8, 159, 255, 1]).with_status_code(200)
                };
                let _ = req.respond(out);
            }
        });
        let c = Client::new(&url, "t", "app");
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("sub/a.bin");
        assert_eq!(download_file(&c, "library/a.bin", &dest).unwrap(), 4);
        assert_eq!(std::fs::read(&dest).unwrap(), vec![0u8, 159, 255, 1]);
        let e = download_file(&c, "library/none.bin", &d.path().join("b.bin")).unwrap_err();
        assert_eq!(e.to_string(), "見つかりません");
        assert!(!d.path().join("b.bin").exists(), "断られたら、ファイルは作らない");
    }

    #[test]
    fn 窓口ごとの要求の形() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr().to_ip().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for mut req in server.incoming_requests() {
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                log.lock().unwrap().push(format!("{} {} {body}", req.method(), req.url()));
                let _ = req.respond(tiny_http::Response::from_string("[]"));
            }
        });
        let c = Client::new(&url, "t", "app");
        index(&c).unwrap();
        search_library(&c, &serde_json::json!({"query": "詩織", "limit": 5})).unwrap();
        search_shelf(&c, &serde_json::json!({"query": "数学"})).unwrap();
        source(&c, "20-projects", "shiori/memory.md").unwrap();
        shelf_list(&c).unwrap();
        shelf_doc(&c, "超実数.md").unwrap();
        doc(&c, "library/a b.md").unwrap();
        list(&c, "library/20-projects/shiori/journal", 3).unwrap();
        pending(&c).unwrap();
        resolve_pending(&c, "tag", "新 タグ", "confirm").unwrap();
        archive(&c, "library/20-projects/shiori/files/a.zip", true).unwrap();
        let log = seen.lock().unwrap().clone();
        assert_eq!(log[10], r#"POST /api/v1/archive {"dry_run":true,"path":"library/20-projects/shiori/files/a.zip"}"#);
        assert_eq!(log[8], "GET /api/v1/pending ");
        assert!(log[9].starts_with("POST /api/v1/pending/resolve?kind=tag&key=%E6%96%B0%20%E3%82%BF%E3%82%B0&action=confirm"));
        assert_eq!(log[0], "GET /api/v1/library-index ");
        assert_eq!(log[1], r#"POST /api/v1/search/library {"limit":5,"query":"詩織"}"#);
        assert_eq!(log[2], r#"POST /api/v1/search/shelf {"query":"数学"}"#);
        assert_eq!(log[3], "GET /api/v1/source?category=20-projects&source=shiori/memory.md ");
        assert_eq!(log[4], "GET /api/v1/shelf ");
        assert!(log[5].starts_with("GET /api/v1/shelf/doc?name=%E8%B6%85"));
        assert_eq!(log[6], "GET /api/v1/doc?path=library/a%20b.md ");
        assert_eq!(log[7], "GET /api/v1/list?path=library/20-projects/shiori/journal&limit=3 ");
    }
}
