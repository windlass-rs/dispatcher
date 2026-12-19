//! `schema.describe`: tables, views, columns, indexes and foreign keys,
//! read from the engine's catalog.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::engine::EngineError;

/// A table or view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TableInfo {
    /// Postgres schema or MySQL database; absent for SQLite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub name: String,
    /// `table` or `view`.
    pub kind: String,
    pub columns: Vec<ColumnInfo>,
    pub indexes: Vec<IndexInfo>,
    pub foreign_keys: Vec<ForeignKeyInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    pub primary_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IndexInfo {
    pub name: String,
    /// Column names (or expressions), in index order.
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForeignKeyInfo {
    /// The constraint name (Postgres, MySQL; SQLite has none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub columns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub references_schema: Option<String>,
    pub references_table: String,
    /// Empty when SQLite's foreign key names no columns (it then refers to
    /// the primary key).
    pub references_columns: Vec<String>,
}

/// What to describe.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub schema: Option<String>,
    pub table: Option<String>,
}

impl Filter {
    pub(crate) fn keeps(&self, schema: Option<&str>, table: &str) -> bool {
        self.table.as_deref().is_none_or(|t| t == table)
            && match (&self.schema, schema) {
                (Some(want), Some(have)) => want == have,
                _ => true,
            }
    }
}

fn err(e: sqlx::Error) -> EngineError {
    EngineError::Database(e.to_string())
}

/// SQLite's schema, from `sqlite_schema` and the table pragmas.
pub(crate) async fn sqlite(
    conn: &mut sqlx::SqliteConnection,
    filter: &Filter,
) -> Result<Vec<TableInfo>, EngineError> {
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, type FROM sqlite_schema \
         WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(err)?;
    let mut out = Vec::new();
    for (name, kind) in tables {
        if !filter.keeps(None, &name) {
            continue;
        }
        let columns = sqlx::query(
            "SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info(?1) ORDER BY cid",
        )
        .bind(&name)
        .fetch_all(&mut *conn)
        .await
        .map_err(err)?
        .iter()
        .map(|r| {
            Ok(ColumnInfo {
                name: r.try_get(0)?,
                data_type: r.try_get(1)?,
                nullable: r.try_get::<i64, _>(2)? == 0,
                default: r.try_get(3)?,
                primary_key: r.try_get::<i64, _>(4)? > 0,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(err)?;

        let index_list: Vec<(String, i64, String)> = sqlx::query_as(
            "SELECT name, \"unique\", origin FROM pragma_index_list(?1) ORDER BY name",
        )
        .bind(&name)
        .fetch_all(&mut *conn)
        .await
        .map_err(err)?;
        let mut indexes = Vec::new();
        for (index, unique, origin) in index_list {
            let cols: Vec<(Option<String>,)> =
                sqlx::query_as("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")
                    .bind(&index)
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(err)?;
            indexes.push(IndexInfo {
                name: index,
                columns: cols
                    .into_iter()
                    .map(|(c,)| c.unwrap_or_else(|| "<expression>".to_owned()))
                    .collect(),
                unique: unique != 0,
                primary: origin == "pk",
            });
        }

        let fk_rows: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(
            "SELECT id, \"table\", \"from\", \"to\" FROM pragma_foreign_key_list(?1) ORDER BY id, seq",
        )
        .bind(&name)
        .fetch_all(&mut *conn)
        .await
        .map_err(err)?;
        let mut foreign_keys: Vec<(i64, ForeignKeyInfo)> = Vec::new();
        for (id, table, from, to) in fk_rows {
            match foreign_keys.last_mut() {
                Some((last, fk)) if *last == id => {
                    fk.columns.push(from);
                    fk.references_columns.extend(to);
                }
                _ => foreign_keys.push((
                    id,
                    ForeignKeyInfo {
                        name: None,
                        columns: vec![from],
                        references_schema: None,
                        references_table: table,
                        references_columns: to.into_iter().collect(),
                    },
                )),
            }
        }
        out.push(TableInfo {
            schema: None,
            name,
            kind,
            columns,
            indexes,
            foreign_keys: foreign_keys.into_iter().map(|(_, fk)| fk).collect(),
        });
    }
    Ok(out)
}

const PG_SYSTEM: &str = "n.nspname NOT IN ('pg_catalog', 'information_schema') \
                         AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%'";

/// Postgres' schema, from the catalog: every schema but the system ones.
pub(crate) async fn postgres(
    conn: &mut sqlx::PgConnection,
    filter: &Filter,
) -> Result<Vec<TableInfo>, EngineError> {
    let tables: Vec<(String, String, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT n.nspname::text, c.relname::text, \
                CASE WHEN c.relkind IN ('v', 'm') THEN 'view' ELSE 'table' END \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND {PG_SYSTEM} \
         ORDER BY 1, 2"
    )))
    .fetch_all(&mut *conn)
    .await
    .map_err(err)?;

    let columns: Vec<(String, String, String, String, bool, Option<String>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT n.nspname::text, c.relname::text, a.attname::text, \
                    format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
                    pg_get_expr(d.adbin, d.adrelid) \
             FROM pg_attribute a \
             JOIN pg_class c ON c.oid = a.attrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE a.attnum > 0 AND NOT a.attisdropped \
               AND c.relkind IN ('r', 'p', 'v', 'm', 'f') AND {PG_SYSTEM} \
             ORDER BY 1, 2, a.attnum"
        )))
        .fetch_all(&mut *conn)
        .await
        .map_err(err)?;

    let indexes: Vec<(String, String, String, bool, bool, Vec<String>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT n.nspname::text, t.relname::text, i.relname::text, ix.indisunique, \
                    ix.indisprimary, \
                    ARRAY(SELECT pg_get_indexdef(ix.indexrelid, k + 1, true) \
                          FROM generate_subscripts(ix.indkey, 1) AS k ORDER BY k)::text[] \
             FROM pg_index ix \
             JOIN pg_class i ON i.oid = ix.indexrelid \
             JOIN pg_class t ON t.oid = ix.indrelid \
             JOIN pg_namespace n ON n.oid = t.relnamespace \
             WHERE {PG_SYSTEM} ORDER BY 1, 2, 3"
        )))
        .fetch_all(&mut *conn)
        .await
        .map_err(err)?;

    type FkRow = (
        String,
        String,
        String,
        Vec<String>,
        String,
        String,
        Vec<String>,
    );
    let fks: Vec<FkRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT n.nspname::text, t.relname::text, c.conname::text, \
                ARRAY(SELECT a.attname::text FROM unnest(c.conkey) WITH ORDINALITY AS k(num, ord) \
                      JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.num \
                      ORDER BY k.ord), \
                fn.nspname::text, ft.relname::text, \
                ARRAY(SELECT a.attname::text FROM unnest(c.confkey) WITH ORDINALITY AS k(num, ord) \
                      JOIN pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.num \
                      ORDER BY k.ord) \
         FROM pg_constraint c \
         JOIN pg_class t ON t.oid = c.conrelid \
         JOIN pg_namespace n ON n.oid = t.relnamespace \
         JOIN pg_class ft ON ft.oid = c.confrelid \
         JOIN pg_namespace fn ON fn.oid = ft.relnamespace \
         WHERE c.contype = 'f' AND {PG_SYSTEM} ORDER BY 1, 2, 3"
    )))
    .fetch_all(&mut *conn)
    .await
    .map_err(err)?;

    let mut out = Vec::new();
    for (schema, name, kind) in tables {
        if !filter.keeps(Some(&schema), &name) {
            continue;
        }
        let same = |s: &str, t: &str| s == schema && t == name;
        let indexes: Vec<IndexInfo> = indexes
            .iter()
            .filter(|i| same(&i.0, &i.1))
            .map(|i| IndexInfo {
                name: i.2.clone(),
                columns: i.5.clone(),
                unique: i.3,
                primary: i.4,
            })
            .collect();
        let pk: Vec<&String> = indexes
            .iter()
            .filter(|i| i.primary)
            .flat_map(|i| &i.columns)
            .collect();
        let columns = columns
            .iter()
            .filter(|c| same(&c.0, &c.1))
            .map(|c| ColumnInfo {
                name: c.2.clone(),
                data_type: c.3.clone(),
                nullable: c.4,
                default: c.5.clone(),
                primary_key: pk.contains(&&c.2),
            })
            .collect();
        let foreign_keys = fks
            .iter()
            .filter(|f| same(&f.0, &f.1))
            .map(|f| ForeignKeyInfo {
                name: Some(f.2.clone()),
                columns: f.3.clone(),
                references_schema: Some(f.4.clone()),
                references_table: f.5.clone(),
                references_columns: f.6.clone(),
            })
            .collect();
        out.push(TableInfo {
            schema: Some(schema),
            name,
            kind,
            columns,
            indexes,
            foreign_keys,
        });
    }
    Ok(out)
}

const MYSQL_SYSTEM: &str = "TABLE_SCHEMA NOT IN ('mysql', 'information_schema', \
                            'performance_schema', 'sys')";

/// MySQL's schema, from `information_schema`: the filter's database, else
/// the connection's, else every database but the system ones. Names are
/// cast to `CHAR` (MySQL 8 reports some as binary).
pub(crate) async fn mysql(
    conn: &mut sqlx::MySqlConnection,
    filter: &Filter,
) -> Result<Vec<TableInfo>, EngineError> {
    let current: Option<String> = sqlx::query_scalar("SELECT CAST(DATABASE() AS CHAR)")
        .fetch_one(&mut *conn)
        .await
        .map_err(err)?;
    let database = filter.schema.clone().or(current);
    let scope = if database.is_some() {
        "TABLE_SCHEMA = ?"
    } else {
        MYSQL_SYSTEM
    };
    // Every query takes the database once, or nothing.
    async fn all<T>(
        conn: &mut sqlx::MySqlConnection,
        sql: String,
        database: &Option<String>,
    ) -> Result<Vec<T>, EngineError>
    where
        T: for<'r> sqlx::FromRow<'r, sqlx::mysql::MySqlRow> + Send + Unpin,
    {
        let mut query = sqlx::query_as::<_, T>(sqlx::AssertSqlSafe(sql));
        if let Some(database) = database {
            query = query.bind(database.clone());
        }
        query.fetch_all(&mut *conn).await.map_err(err)
    }

    let tables: Vec<(String, String, String)> = all(
        conn,
        format!(
            "SELECT CAST(TABLE_SCHEMA AS CHAR), CAST(TABLE_NAME AS CHAR), \
                    CASE WHEN TABLE_TYPE = 'VIEW' THEN 'view' ELSE 'table' END \
             FROM information_schema.TABLES WHERE {scope} ORDER BY 1, 2"
        ),
        &database,
    )
    .await?;

    type ColumnRow = (String, String, String, String, i64, Option<String>, i64);
    let columns: Vec<ColumnRow> = all(
        conn,
        format!(
            "SELECT CAST(TABLE_SCHEMA AS CHAR), CAST(TABLE_NAME AS CHAR), \
                    CAST(COLUMN_NAME AS CHAR), CAST(COLUMN_TYPE AS CHAR), \
                    CAST(IS_NULLABLE = 'YES' AS SIGNED), CAST(COLUMN_DEFAULT AS CHAR), \
                    CAST(COLUMN_KEY = 'PRI' AS SIGNED) \
             FROM information_schema.COLUMNS WHERE {scope} \
             ORDER BY TABLE_SCHEMA, TABLE_NAME, ORDINAL_POSITION"
        ),
        &database,
    )
    .await?;

    let index_rows: Vec<(String, String, String, i64, Option<String>)> = all(
        conn,
        format!(
            "SELECT CAST(TABLE_SCHEMA AS CHAR), CAST(TABLE_NAME AS CHAR), \
                    CAST(INDEX_NAME AS CHAR), CAST(NON_UNIQUE AS SIGNED), \
                    CAST(COLUMN_NAME AS CHAR) \
             FROM information_schema.STATISTICS WHERE {scope} \
             ORDER BY TABLE_SCHEMA, TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX"
        ),
        &database,
    )
    .await?;

    type FkRow = (String, String, String, String, String, String, String);
    let fk_rows: Vec<FkRow> = all(
        conn,
        format!(
            "SELECT CAST(TABLE_SCHEMA AS CHAR), CAST(TABLE_NAME AS CHAR), \
                    CAST(CONSTRAINT_NAME AS CHAR), CAST(COLUMN_NAME AS CHAR), \
                    CAST(REFERENCED_TABLE_SCHEMA AS CHAR), CAST(REFERENCED_TABLE_NAME AS CHAR), \
                    CAST(REFERENCED_COLUMN_NAME AS CHAR) \
             FROM information_schema.KEY_COLUMN_USAGE \
             WHERE REFERENCED_TABLE_NAME IS NOT NULL AND {scope} \
             ORDER BY TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION"
        ),
        &database,
    )
    .await?;

    let mut out = Vec::new();
    for (schema, name, kind) in tables {
        if !filter.keeps(Some(&schema), &name) {
            continue;
        }
        let same = |s: &str, t: &str| s == schema && t == name;
        let columns = columns
            .iter()
            .filter(|c| same(&c.0, &c.1))
            .map(|c| ColumnInfo {
                name: c.2.clone(),
                data_type: c.3.clone(),
                nullable: c.4 != 0,
                default: c.5.clone(),
                primary_key: c.6 != 0,
            })
            .collect();
        let mut indexes: Vec<IndexInfo> = Vec::new();
        for row in index_rows.iter().filter(|i| same(&i.0, &i.1)) {
            let column = row.4.clone().unwrap_or_else(|| "<expression>".to_owned());
            match indexes.last_mut() {
                Some(index) if index.name == row.2 => index.columns.push(column),
                _ => indexes.push(IndexInfo {
                    name: row.2.clone(),
                    columns: vec![column],
                    unique: row.3 == 0,
                    primary: row.2 == "PRIMARY",
                }),
            }
        }
        let mut foreign_keys: Vec<ForeignKeyInfo> = Vec::new();
        for row in fk_rows.iter().filter(|f| same(&f.0, &f.1)) {
            match foreign_keys.last_mut() {
                Some(fk) if fk.name.as_deref() == Some(row.2.as_str()) => {
                    fk.columns.push(row.3.clone());
                    fk.references_columns.push(row.6.clone());
                }
                _ => foreign_keys.push(ForeignKeyInfo {
                    name: Some(row.2.clone()),
                    columns: vec![row.3.clone()],
                    references_schema: Some(row.4.clone()),
                    references_table: row.5.clone(),
                    references_columns: vec![row.6.clone()],
                }),
            }
        }
        out.push(TableInfo {
            schema: Some(schema),
            name,
            kind,
            columns,
            indexes,
            foreign_keys,
        });
    }
    Ok(out)
}
