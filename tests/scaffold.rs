//! Entities written from a database. Each file in `scaffolded` is what `scaffold` returns for the tables below, compiled with
//! this test. Run it with `LINQRS_WRITE_SCAFFOLD=1` to write them anew.
#![cfg(all(feature = "dbctx", feature = "json", feature = "time", feature = "uuid", feature = "rust_decimal", any(all(feature = "db-sqlite", feature = "db-sqlite-async"), feature = "db-postgres", feature = "db-mysql", feature = "db-sqlserver")))]

use linqrs::query::{Migration, RawSql, SharedConnection};

/// Compares `program` with the file, or writes it.
#[track_caller]
fn compare(database: &str, program: &str) {
    let path = format!("{}/tests/scaffolded/{database}.rs", env!("CARGO_MANIFEST_DIR"));
    if std::env::var_os("LINQRS_WRITE_SCAFFOLD").is_some() {
        std::fs::write(&path, program).unwrap();
        return;
    }
    assert_eq!(program, std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n"), "{database}");
}

#[cfg(all(feature = "db-sqlite", feature = "db-sqlite-async"))]
mod sqlite {
    use super::*;
    use linqrs::query::DbContext;

    #[allow(dead_code)]
    mod generated {
        include!("scaffolded/sqlite.rs");
    }

    const TABLES: &str = r#"
        CREATE TABLE "Authors" ("Id" INTEGER NOT NULL CONSTRAINT "PK_Authors" PRIMARY KEY AUTOINCREMENT, "FullName" TEXT NOT NULL, "Balance" DECIMAL(10,2) NOT NULL DEFAULT 0, "IsActive" BOOLEAN NOT NULL DEFAULT 1, "Joined" DATETIME);
        CREATE UNIQUE INDEX "IX_Authors_FullName" ON "Authors" ("FullName");
        CREATE TABLE blogs (id INTEGER PRIMARY KEY, title TEXT NOT NULL DEFAULT 'it''s new', stars INT DEFAULT 3, rating REAL NOT NULL, owner_id INTEGER NOT NULL REFERENCES "Authors" ("Id") ON DELETE CASCADE, loud TEXT AS (title || '!') STORED, CONSTRAINT "CK_stars" CHECK (stars < 100), CHECK (rating >= 0));
        CREATE INDEX "IX_blogs_owner_id" ON blogs (owner_id);
        CREATE INDEX by_stars ON blogs (stars DESC, title) WHERE stars > 1;
        CREATE INDEX odd ON blogs (lower(title));
        CREATE TABLE blog_tags (blog_id INTEGER NOT NULL REFERENCES blogs (id) ON DELETE CASCADE, tag TEXT NOT NULL, "type" BLOB, PRIMARY KEY (blog_id, tag));
        CREATE TABLE nodes (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES nodes (id) ON DELETE SET NULL);
        CREATE INDEX "IX_nodes_parent_id" ON nodes (parent_id);
        CREATE TABLE reviews (id INTEGER PRIMARY KEY, author_full_name TEXT NOT NULL REFERENCES "Authors" ("FullName") ON DELETE CASCADE);
        CREATE INDEX "IX_reviews_author_full_name" ON reviews (author_full_name);
        CREATE VIEW blog_titles AS SELECT id, title FROM blogs;
        CREATE TABLE "__EFMigrationsHistory" ("MigrationId" TEXT NOT NULL PRIMARY KEY);
    "#;

    #[tokio::test]
    async fn entities_of_sqlite() {
        let conn = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
        conn.lock().execute_batch(TABLES).unwrap();
        let program = conn.scaffold("ShopDb", &[]).unwrap();
        compare("sqlite", &program);

        // The other driver writes the same, and so does a database that these entities have made.
        let other = SharedConnection::connect("sqlite::memory:").await.unwrap();
        other.execute_sql_async(RawSql::trusted(TABLES)).await.unwrap();
        assert_eq!(other.scaffold_async("ShopDb", &[]).await.unwrap(), program);
        let some = conn.scaffold("Some", &["Blogs", "blog_tags"]).unwrap();
        assert!(some.contains("pub struct Blog {") && some.contains("The foreign key `FK_blogs_Authors_owner_id` to `Authors` is left out") && !some.contains("struct Author"), "{some}");
        assert!(conn.scaffold("Some", &["nothing"]).unwrap_err().to_string().contains("no table `nothing`"));
        assert!(conn.scaffold("a b", &[]).is_err());
        if std::env::var_os("LINQRS_WRITE_SCAFFOLD").is_none() {
            let made = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
            let db = generated::ShopDb::new(made.clone());
            db.ensure_created().unwrap();
            made.lock().execute_batch("CREATE VIEW blog_titles AS SELECT id, title FROM blogs").unwrap();
            let again = made.scaffold("ShopDb", &[]).unwrap();
            let notes = |line: &&str| !line.starts_with("//");
            assert_eq!(again.lines().filter(notes).collect::<Vec<_>>(), program.lines().filter(notes).collect::<Vec<_>>());
        }
    }
}

/// The entities make tables from which the same entities are written.
#[allow(unused_macros)]
macro_rules! same_again {
    ($generated:ident, $conn:ident, $program:ident, $view:expr) => {
        if std::env::var_os("LINQRS_WRITE_SCAFFOLD").is_none() {
            let db = $generated::ShopDb::new($conn.clone());
            db.ensure_deleted_async().await.unwrap();
            db.ensure_created_async().await.unwrap();
            db.migrate_async(&[Migration::new("1_view", $view)]).await.unwrap();
            assert_eq!($conn.scaffold_async("ShopDb", &[]).await.unwrap(), $program);
        }
    };
}

#[cfg(feature = "db-postgres")]
mod postgres {
    use super::*;
    use linqrs::query::DbContext;

    #[allow(dead_code)]
    mod generated {
        include!("scaffolded/postgres.rs");
    }

    const TABLES: &str = r#"
        CREATE TYPE mood AS ENUM ('good', 'bad');
        CREATE TABLE "Customers" ("Id" bigint GENERATED BY DEFAULT AS IDENTITY CONSTRAINT "PK_Customers" PRIMARY KEY, "FullName" varchar(100) NOT NULL, "CreatedAt" timestamptz NOT NULL DEFAULT now(), "IsActive" boolean NOT NULL DEFAULT true, "Mood" mood NOT NULL DEFAULT 'good');
        CREATE UNIQUE INDEX "IX_Customers_FullName" ON "Customers" ("FullName");
        CREATE TABLE products (code uuid CONSTRAINT "PK_products" PRIMARY KEY DEFAULT gen_random_uuid(), name text NOT NULL DEFAULT 'it''s', price numeric(10,2) NOT NULL, weight real, size double precision NOT NULL DEFAULT 2.5, small smallint NOT NULL, tags jsonb, raw json, data bytea,
            day date, clock time NOT NULL, made timestamp, length interval, doubled numeric GENERATED ALWAYS AS (price * 2) STORED, CONSTRAINT "CK_price" CHECK (price >= 0));
        CREATE INDEX by_price ON products (price DESC, name) WHERE price > 1;
        CREATE INDEX by_tags ON products USING gin (tags);
        CREATE TABLE orders (id serial CONSTRAINT "PK_orders" PRIMARY KEY, customer_id bigint NOT NULL CONSTRAINT "FK_orders_Customers_customer_id" REFERENCES "Customers" ON DELETE CASCADE, product_code uuid CONSTRAINT "FK_orders_products_product_code" REFERENCES products ON DELETE SET NULL, "type" text, number integer NOT NULL DEFAULT 7);
        CREATE INDEX "IX_orders_customer_id" ON orders (customer_id);
        CREATE INDEX "IX_orders_product_code" ON orders (product_code);
        CREATE TABLE seats (id bigint GENERATED BY DEFAULT AS IDENTITY CONSTRAINT "PK_seats" PRIMARY KEY, "row" integer NOT NULL, "type" text NOT NULL, area text);
        CREATE UNIQUE INDEX "IX_seats_row_type" ON seats ("row", "type");
        CREATE UNIQUE INDEX "IX_seats_area" ON seats (area);
        CREATE TABLE reviews (id bigint GENERATED BY DEFAULT AS IDENTITY CONSTRAINT "PK_reviews" PRIMARY KEY, customer_full_name varchar(100) NOT NULL CONSTRAINT "FK_reviews_Customers_customer_full_name" REFERENCES "Customers" ("FullName") ON DELETE CASCADE, seat_row integer, seat_type text, CONSTRAINT to_seat FOREIGN KEY (seat_row, seat_type) REFERENCES seats ("row", "type") ON DELETE SET NULL);
        CREATE TABLE tours (id bigint GENERATED BY DEFAULT AS IDENTITY CONSTRAINT "PK_tours" PRIMARY KEY, area text CONSTRAINT to_area REFERENCES seats (area));
        CREATE INDEX "IX_reviews_customer_full_name" ON reviews (customer_full_name);
        CREATE INDEX "IX_reviews_seat_row_seat_type" ON reviews (seat_row, seat_type);
        CREATE TABLE order_notes (order_id integer NOT NULL CONSTRAINT to_order REFERENCES orders ON DELETE RESTRICT, line integer NOT NULL, note text, CONSTRAINT "PK_order_notes" PRIMARY KEY (order_id, line));
        CREATE VIEW order_counts AS SELECT customer_id, count(*) AS orders FROM orders GROUP BY customer_id;
    "#;

    #[tokio::test]
    async fn entities_of_postgres() {
        let Ok(url) = std::env::var("LINQRS_POSTGRES_URL") else {
            return;
        };
        let conn = SharedConnection::connect_postgres(&format!("{url}?options[search_path]=linqrs_scaffold")).await.unwrap();
        conn.execute_sql_async(RawSql::trusted("DROP SCHEMA IF EXISTS linqrs_scaffold CASCADE; CREATE SCHEMA linqrs_scaffold")).await.unwrap();
        conn.execute_sql_async(RawSql::trusted(TABLES)).await.unwrap();
        let program = conn.scaffold_schemas_async("ShopDb", &["linqrs_scaffold"], &[]).await.unwrap();
        compare("postgres", &program);
        // An entity has no `gin` index, no default for a date that is no `Option`, and no `serial`.
        let program: Vec<&str> = program.lines().filter(|line| !line.trim_start().starts_with("//")).collect();
        if std::env::var_os("LINQRS_WRITE_SCAFFOLD").is_none() {
            let db = generated::ShopDb::new(conn.clone());
            db.ensure_deleted_async().await.unwrap();
            db.ensure_created_async().await.unwrap();
            db.migrate_async(&[Migration::new("1_view", "CREATE VIEW order_counts AS SELECT customer_id, count(*) AS orders FROM orders GROUP BY customer_id")]).await.unwrap();
            assert_eq!(conn.scaffold_schemas_async("ShopDb", &["linqrs_scaffold"], &[]).await.unwrap().lines().collect::<Vec<_>>(), program);
        }
    }
}

#[cfg(feature = "db-sqlserver")]
mod sqlserver {
    use super::*;
    use linqrs::query::DbContext;

    #[allow(dead_code)]
    mod generated {
        include!("scaffolded/sqlserver.rs");
    }

    const TABLES: &str = r#"
        CREATE TABLE [Customers] ([Id] bigint IDENTITY CONSTRAINT [PK_Customers] PRIMARY KEY, [FullName] nvarchar(100) NOT NULL, [Code] nvarchar(450) NULL, [CreatedAt] datetime2 NOT NULL DEFAULT (getutcdate()), [IsActive] bit NOT NULL DEFAULT 1, [Mood] nchar(10) NOT NULL DEFAULT N'good', [Version] rowversion);
        CREATE UNIQUE INDEX [IX_Customers_FullName] ON [Customers] ([FullName]);
        CREATE UNIQUE INDEX [IX_Customers_Code] ON [Customers] ([Code]) WHERE [Code] IS NOT NULL;
        CREATE TABLE [products] ([id] int IDENTITY CONSTRAINT [PK_products] PRIMARY KEY, [name] nvarchar(max) NOT NULL DEFAULT N'it''s', [price] decimal(18,2) NOT NULL DEFAULT 1.5, [cost] money, [weight] real, [size] float NOT NULL DEFAULT 2.5, [small] smallint NOT NULL, [byte] tinyint NOT NULL,
            [guid] uniqueidentifier NOT NULL DEFAULT (newid()), [data] varbinary(max), [day] date, [clock] time NOT NULL, [seen] datetimeoffset(3), [old] datetime, [doubled] AS ([price] * 2) PERSISTED, [loud] AS ([name] + N'!'), CONSTRAINT [CK_price] CHECK ([price] >= 0));
        CREATE INDEX [by_price] ON [products] ([price] DESC, [small]) WHERE [small] > 1;
        CREATE INDEX [with_more] ON [products] ([small]) INCLUDE ([name]);
        CREATE TABLE [orders] ([id] int IDENTITY CONSTRAINT [PK_orders] PRIMARY KEY, [customer_id] bigint NOT NULL CONSTRAINT [FK_orders_Customers_customer_id] REFERENCES [Customers] ([Id]) ON DELETE CASCADE, [product_id] int CONSTRAINT [FK_orders_products_product_id] REFERENCES [products] ON DELETE SET NULL, [type] nvarchar(450), [number] int NOT NULL DEFAULT 7);
        CREATE INDEX [IX_orders_customer_id] ON [orders] ([customer_id]);
        CREATE INDEX [IX_orders_product_id] ON [orders] ([product_id]);
        CREATE INDEX [IX_orders_type] ON [orders] ([type]);
        CREATE TABLE [reviews] ([id] bigint IDENTITY CONSTRAINT [PK_reviews] PRIMARY KEY, [customer_full_name] nvarchar(100) NOT NULL CONSTRAINT [FK_reviews_Customers_customer_full_name] REFERENCES [Customers] ([FullName]) ON DELETE CASCADE);
        CREATE INDEX [IX_reviews_customer_full_name] ON [reviews] ([customer_full_name]);
        CREATE TABLE [order_notes] ([order_id] int NOT NULL CONSTRAINT [to_order] REFERENCES [orders], [line] int NOT NULL, [note] nvarchar(max), CONSTRAINT [PK_order_notes] PRIMARY KEY ([order_id], [line]));
GO
        CREATE VIEW [order_counts] AS SELECT [customer_id], count(*) AS [orders] FROM [orders] GROUP BY [customer_id];
    "#;

    #[tokio::test]
    async fn entities_of_sqlserver() {
        let Ok(url) = std::env::var("LINQRS_SQLSERVER_URL") else {
            return;
        };
        let server = SharedConnection::connect_sqlserver(&url).await.unwrap();
        server.execute_sql_async(RawSql::trusted("IF DB_ID(N'linqrs_scaffold') IS NULL BEGIN CREATE DATABASE linqrs_scaffold; ALTER DATABASE linqrs_scaffold SET READ_COMMITTED_SNAPSHOT ON END")).await.unwrap();
        let conn = SharedConnection::connect_sqlserver(&format!("{};Database=linqrs_scaffold", url.trim_end_matches(';'))).await.unwrap();
        generated::ShopDb::new(conn.clone()).ensure_deleted_async().await.unwrap();
        conn.execute_sql_async(RawSql::trusted(TABLES)).await.unwrap();
        let program = conn.scaffold_async("ShopDb", &[]).await.unwrap();
        compare("sqlserver", &program);
        let program: Vec<&str> = program.lines().filter(|line| !line.trim_start().starts_with("//")).collect();
        if std::env::var_os("LINQRS_WRITE_SCAFFOLD").is_none() {
            let db = generated::ShopDb::new(conn.clone());
            db.ensure_deleted_async().await.unwrap();
            db.ensure_created_async().await.unwrap();
            db.migrate_async(&[Migration::new("1_view", "CREATE VIEW order_counts AS SELECT customer_id, count(*) AS orders FROM orders GROUP BY customer_id")]).await.unwrap();
            assert_eq!(conn.scaffold_async("ShopDb", &[]).await.unwrap().lines().collect::<Vec<_>>(), program);
        }
    }
}

#[cfg(feature = "db-mysql")]
mod mysql {
    use super::*;
    use linqrs::query::DbContext;

    #[allow(dead_code)]
    mod generated {
        include!("scaffolded/mysql.rs");
    }

    const TABLES: &str = r#"
        CREATE TABLE customers (id bigint NOT NULL AUTO_INCREMENT PRIMARY KEY, full_name varchar(100) NOT NULL, code char(36) NOT NULL, created_at datetime(6) NOT NULL DEFAULT (now(6)), is_active tinyint(1) NOT NULL DEFAULT 1, mood enum('good','bad') NOT NULL DEFAULT 'good', UNIQUE INDEX IX_customers_full_name (full_name));
        CREATE TABLE products (id int unsigned NOT NULL AUTO_INCREMENT PRIMARY KEY, name longtext NOT NULL DEFAULT ('it''s'), price decimal(10,2) NOT NULL DEFAULT 1.50, big bigint unsigned, weight float, size double NOT NULL DEFAULT 2.5, small smallint NOT NULL, tags json, data longblob, day date, clock time(6) NOT NULL, seen timestamp NULL,
            doubled decimal(65,30) GENERATED ALWAYS AS (price * 2) STORED, loud varchar(300) GENERATED ALWAYS AS (concat('it''s ', small)) VIRTUAL, CONSTRAINT CK_price CHECK (price >= 0), INDEX by_price (price DESC, small));
        CREATE TABLE orders (id int NOT NULL AUTO_INCREMENT PRIMARY KEY, customer_id bigint NOT NULL, product_id int unsigned, `type` varchar(255), number int NOT NULL DEFAULT 7, INDEX IX_orders_customer_id (customer_id), INDEX IX_orders_product_id (product_id), INDEX IX_orders_type (`type`),
            CONSTRAINT FK_orders_customers_customer_id FOREIGN KEY (customer_id) REFERENCES customers (id) ON DELETE CASCADE, CONSTRAINT FK_orders_products_product_id FOREIGN KEY (product_id) REFERENCES products (id) ON DELETE SET NULL);
        CREATE TABLE reviews (id bigint NOT NULL AUTO_INCREMENT PRIMARY KEY, customer_full_name varchar(100) NOT NULL, INDEX IX_reviews_customer_full_name (customer_full_name),
            CONSTRAINT FK_reviews_customers_customer_full_name FOREIGN KEY (customer_full_name) REFERENCES customers (full_name) ON DELETE CASCADE);
        CREATE TABLE order_notes (order_id int NOT NULL, line int NOT NULL, note longtext, PRIMARY KEY (order_id, line), CONSTRAINT to_order FOREIGN KEY (order_id) REFERENCES orders (id) ON DELETE RESTRICT);
        CREATE VIEW order_counts AS SELECT customer_id, count(*) AS orders FROM orders GROUP BY customer_id;
    "#;

    #[tokio::test]
    async fn entities_of_mysql() {
        let Ok(url) = std::env::var("LINQRS_MYSQL_URL") else {
            return;
        };
        let server = SharedConnection::connect_mysql(&url).await.unwrap();
        server.execute_sql_async(RawSql::trusted("DROP DATABASE IF EXISTS linqrs_scaffold; CREATE DATABASE linqrs_scaffold")).await.unwrap();
        let conn = SharedConnection::connect_mysql(&format!("{}/linqrs_scaffold", url.trim_end_matches('/'))).await.unwrap();
        conn.execute_sql_async(RawSql::trusted(TABLES)).await.unwrap();
        let program = conn.scaffold_async("ShopDb", &[]).await.unwrap();
        compare("mysql", &program);
        same_again!(generated, conn, program, "CREATE VIEW order_counts AS SELECT customer_id, count(*) AS orders FROM orders GROUP BY customer_id");
    }
}
