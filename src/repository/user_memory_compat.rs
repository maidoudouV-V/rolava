//! TODO: 下下个版本删除本模块、repository.rs 中的声明和数据库初始化中的调用。
//! 兼容带 memory_id 的多条个人记忆，按原显示顺序合并并保留前 500 个字符。

use anyhow::Result;
use rusqlite::Connection;

pub(super) fn migrate(connection: &mut Connection) -> Result<()> {
    let legacy: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('user_memories') WHERE name = 'memory_id')",
        [],
        |row| row.get(0),
    )?;
    if !legacy {
        return Ok(());
    }

    let tx = connection.transaction()?;
    tx.execute_batch("ALTER TABLE user_memories RENAME TO user_memories_legacy;")?;
    tx.execute_batch(super::user_memory::CREATE_TABLE)?;
    tx.execute_batch(
        "INSERT INTO user_memories (source, bot_id, user_id, content, created_at, updated_at)
         SELECT source, bot_id, user_id,
                substr(group_concat(content, char(10)), 1, 500),
                min(created_at), max(updated_at)
         FROM (
             SELECT source, bot_id, user_id, content, created_at, updated_at
             FROM user_memories_legacy
             WHERE length(trim(content)) > 0
             ORDER BY id DESC
         )
         GROUP BY source, bot_id, user_id;
         DROP TABLE user_memories_legacy;",
    )?;
    tx.commit()?;
    Ok(())
}
