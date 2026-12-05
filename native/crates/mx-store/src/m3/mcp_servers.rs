//! `mcp_servers`: managed remote MCP servers (M3, owner: agent). Secrets
//! (bearer tokens, header values, OAuth tokens) live in the Keychain, never
//! here.

use mx_proto::m3::agent::McpServer;
use rusqlite::{OptionalExtension, Row, params};

use super::{enum_parse, enum_text, json_parse, json_text};
use crate::error::{Result, map_unique};
use crate::tx::{Queries, WriteTx};

const COLS: &str = "id, name, url, transport, auth, header_names, client_id, scope, repo_id,
    enabled, source, status, error, tool_count, updated_at";

struct Raw {
    id: String,
    name: String,
    url: String,
    transport: String,
    auth: String,
    header_names: String,
    client_id: Option<String>,
    scope: String,
    repo_id: Option<String>,
    enabled: bool,
    source: String,
    status: String,
    error: Option<String>,
    tool_count: Option<u32>,
    updated_at: i64,
}

fn row(r: &Row<'_>) -> rusqlite::Result<Raw> {
    Ok(Raw {
        id: r.get(0)?,
        name: r.get(1)?,
        url: r.get(2)?,
        transport: r.get(3)?,
        auth: r.get(4)?,
        header_names: r.get(5)?,
        client_id: r.get(6)?,
        scope: r.get(7)?,
        repo_id: r.get(8)?,
        enabled: r.get(9)?,
        source: r.get(10)?,
        status: r.get(11)?,
        error: r.get(12)?,
        tool_count: r.get(13)?,
        updated_at: r.get(14)?,
    })
}

impl Raw {
    fn finish(self) -> Result<McpServer> {
        Ok(McpServer {
            id: self.id,
            name: self.name,
            url: self.url,
            transport: enum_parse("mcp_servers.transport", &self.transport)?,
            auth: enum_parse("mcp_servers.auth", &self.auth)?,
            header_names: json_parse("mcp_servers.header_names", &self.header_names)?,
            client_id: self.client_id,
            scope: enum_parse("mcp_servers.scope", &self.scope)?,
            repo_id: self.repo_id,
            enabled: self.enabled,
            source: enum_parse("mcp_servers.source", &self.source)?,
            status: enum_parse("mcp_servers.status", &self.status)?,
            error: self.error,
            tool_count: self.tool_count,
            updated_at: self.updated_at,
            // M4 foundation: local servers are never org servers.
            org_id: None,
            shadowed: None,
        })
    }
}

/// Every server, by name.
pub fn list(q: &impl Queries) -> Result<Vec<McpServer>> {
    let mut stmt = q.conn().prepare_cached(&format!(
        "SELECT {COLS} FROM mcp_servers ORDER BY name COLLATE NOCASE, id"
    ))?;
    let raws = stmt
        .query_map([], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raws.into_iter().map(Raw::finish).collect()
}

pub fn find(q: &impl Queries, id: &str) -> Result<Option<McpServer>> {
    q.conn()
        .query_row(
            &format!("SELECT {COLS} FROM mcp_servers WHERE id = ?1"),
            [id],
            row,
        )
        .optional()?
        .map(Raw::finish)
        .transpose()
}

pub fn get(q: &impl Queries, id: &str) -> Result<McpServer> {
    find(q, id)?.ok_or_else(|| super::not_found("mcp server", id))
}

/// Inserts or replaces a server (by id). A duplicate name is a `Conflict`.
pub fn upsert(w: &mut WriteTx<'_>, s: &McpServer) -> Result<McpServer> {
    w.tx.execute(
        &format!(
            "INSERT INTO mcp_servers ({COLS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT (id) DO UPDATE SET name = excluded.name, url = excluded.url,
                 transport = excluded.transport, auth = excluded.auth,
                 header_names = excluded.header_names, client_id = excluded.client_id,
                 scope = excluded.scope, repo_id = excluded.repo_id, enabled = excluded.enabled,
                 source = excluded.source, status = excluded.status, error = excluded.error,
                 tool_count = excluded.tool_count, updated_at = excluded.updated_at"
        ),
        params![
            s.id,
            s.name,
            s.url,
            enum_text(&s.transport),
            enum_text(&s.auth),
            json_text("mcp_servers.header_names", &s.header_names)?,
            s.client_id,
            enum_text(&s.scope),
            s.repo_id,
            s.enabled,
            enum_text(&s.source),
            enum_text(&s.status),
            s.error,
            s.tool_count,
            s.updated_at
        ],
    )
    .map_err(|e| map_unique(e, || format!("an MCP server named {:?} exists", s.name)))?;
    get(w, &s.id)
}

pub fn delete(w: &mut WriteTx<'_>, id: &str) -> Result<()> {
    let n =
        w.tx.execute("DELETE FROM mcp_servers WHERE id = ?1", [id])?;
    if n == 0 {
        return Err(super::not_found("mcp server", id));
    }
    Ok(())
}
