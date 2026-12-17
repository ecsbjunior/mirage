//! Núcleo do mirage: tipos de valor, catálogo, armazenamento e executor.
//!
//! Não depende de SQL textual, de protocolo de rede nem de Node.

pub mod catalog;
pub mod datetime;
mod derivada;
pub mod error;
pub mod exec;
mod group;
pub mod index;
mod join;
pub mod jsonb;
pub mod plan;
pub mod prepare;
pub mod session;
pub mod types;

pub use catalog::{Column, Database, Schema, Table, TableName};
pub use error::{Error, Result};
pub use exec::{describe, execute};
pub use plan::{CmpOp, ColumnMeta, Expr, OrderBy, QueryResult, Select, SelectItem, Statement};
pub use prepare::{Prepared, bind, prepare};
pub use session::Session;
pub use types::{DataType, Value};
