use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, OptionalExtension};

use super::db_manager::QQChatContextManager;

pub(super) const CREATE_TABLE: &str = "
    CREATE TABLE IF NOT EXISTS user_memories (
        source      TEXT NOT NULL,
        bot_id      TEXT NOT NULL,
        user_id     TEXT NOT NULL,
        content     TEXT NOT NULL CHECK(length(content) BETWEEN 1 AND 500),
        created_at  INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL,
        PRIMARY KEY (source, bot_id, user_id)
    );
";

/// 一条按机器人账号和 QQ 用户隔离的长期用户记忆。
#[derive(Debug, Clone)]
pub struct UserMemoryRecord {
    /// 记忆正文。
    pub content: String,
    pub updated_at: i64,
}

/// 管理页面批量读取时携带所属 QQ 号。
#[derive(Debug, Clone)]
pub struct OwnedUserMemoryRecord {
    pub user_id: String,
    pub content: String,
    pub updated_at: i64,
}

impl QQChatContextManager {
    /// 每个用户保存一份完整记忆，已有记忆时覆盖正文。
    pub fn set_user_memory(
        &self,
        source: &str,
        bot_id: &str,
        user_id: &str,
        content: &str,
    ) -> Result<()> {
        let now = Utc::now().timestamp();
        let connection = self.conn_pool.get()?;
        connection.execute(
            "
            INSERT INTO user_memories (
                source, bot_id, user_id, content, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?5)
            ON CONFLICT(source, bot_id, user_id) DO UPDATE
            SET content = excluded.content, updated_at = excluded.updated_at
            ",
            params![source, bot_id, user_id, content, now],
        )?;
        Ok(())
    }

    /// 清空指定用户的个人记忆。
    pub fn delete_user_memory(&self, source: &str, bot_id: &str, user_id: &str) -> Result<bool> {
        let changed = self.conn_pool.get()?.execute(
            "
            DELETE FROM user_memories
            WHERE source = ?1 AND bot_id = ?2 AND user_id = ?3
            ",
            params![source, bot_id, user_id],
        )?;
        Ok(changed != 0)
    }

    /// 读取指定用户的唯一一份个人记忆。
    pub fn get_user_memory(
        &self,
        source: &str,
        bot_id: &str,
        user_id: &str,
    ) -> Result<Option<UserMemoryRecord>> {
        let connection = self.conn_pool.get()?;
        Ok(connection
            .query_row(
                "
            SELECT content, updated_at
            FROM user_memories
            WHERE source = ?1 AND bot_id = ?2 AND user_id = ?3
            ",
                params![source, bot_id, user_id],
                |row| {
                    Ok(UserMemoryRecord {
                        content: row.get(0)?,
                        updated_at: row.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    /// 批量读取一组群成员已有的记忆，避免逐成员查询数据库。
    pub fn get_user_memories_for_users(
        &self,
        source: &str,
        bot_id: &str,
        user_ids: &[String],
    ) -> Result<Vec<OwnedUserMemoryRecord>> {
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = std::iter::repeat_n("?", user_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT user_id, content, updated_at FROM user_memories
             WHERE source = ? AND bot_id = ? AND user_id IN ({})
             ORDER BY user_id ASC",
            placeholders
        );
        let mut values = Vec::<rusqlite::types::Value>::with_capacity(user_ids.len() + 2);
        values.push(source.to_string().into());
        values.push(bot_id.to_string().into());
        values.extend(user_ids.iter().cloned().map(Into::into));
        let connection = self.conn_pool.get()?;
        let mut statement = connection.prepare(&sql)?;
        let records = statement
            .query_map(rusqlite::params_from_iter(values), |row| {
                Ok(OwnedUserMemoryRecord {
                    user_id: row.get(0)?,
                    content: row.get(1)?,
                    updated_at: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(records)
    }
}
