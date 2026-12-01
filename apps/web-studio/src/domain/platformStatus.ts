/**
 * Presentation of the platform-status card and the roadmap's foundation line.
 *
 * The API reports which engine it opened (`database_dialect`), so the console
 * names that engine instead of assuming PostgreSQL. Values are kept here, out
 * of the component, because they are the kind of branch that silently rots
 * behind a hard-coded label.
 */

export type DatabaseDialect = "postgresql" | "sqlite" | "unknown";

export function databaseName(dialect: string): string {
  switch (dialect) {
    case "postgresql":
      return "PostgreSQL";
    case "sqlite":
      return "SQLite";
    default:
      return "Database";
  }
}

export function queueLabel(dialect: string): string {
  return dialect === "sqlite" ? "Durable SQLite queue" : "Durable PostgreSQL queue";
}

/**
 * P0 describes what a deployment actually contains. A preview store is not the
 * production database, and claiming PostgreSQL while a SQLite file answers is
 * exactly the drift this sentence exists to prevent.
 */
export function platformFoundationDetail(dialect: string): string {
  if (dialect === "sqlite") {
    return "Rust API, Vue 3 Studio, SQLite preview store and durable task queue. Production adds PostgreSQL and Redis.";
  }
  return "Rust API, Vue 3 Studio, PostgreSQL, Redis and durable task queue.";
}
