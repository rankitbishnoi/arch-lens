//! A small repository with code and meaning for the query tests: three containers (one owning
//! no code), a path two containers claim, unclaimed code, a module file with annotations and a
//! flow, a cross-module flow file and a ticket record.

use std::path::{Path, PathBuf};

use arch_core::index::Index;
use arch_core::query::{Query, QueryCache};

use super::index::{branch, folder, index, open};
use super::{commit_all, init, write};

pub const SYSTEM: &str = r#"{
  "actors": [{ "id": "sys:buyer", "label": "Buyer" }],
  "external": [{ "id": "ext:pay", "label": "Payments" }],
  "containers": [
    { "id": "sys:orders", "label": "Orders", "kind": "service", "paths": ["services/orders/**"] },
    { "id": "sys:billing", "label": "Billing", "paths": ["services/billing/**", "services/orders/shared/**"] },
    { "id": "sys:docs", "label": "Docs" }
  ],
  "infra": [{ "id": "infra:db", "label": "Database", "kind": "database" }],
  "edges": [{ "from": "sys:orders", "to": "infra:db", "relation": "writes" }]
}
"#;

pub const ORDERS_MODULE: &str = r#"{
  "module": "orders",
  "annotations": {
    "t:Order": { "description": "Takes orders", "tags": ["core"] }
  },
  "flows": [
    {
      "id": "api:place",
      "type": "api",
      "label": "Place an order",
      "steps": [
        { "from": "sys:buyer", "to": "t:Order#place", "label": "POST /orders" },
        { "from": "t:Order#place", "to": "t:Invoice#pay" },
        { "from": "t:Invoice#pay", "to": "t:Invoice#refund" },
        { "from": "t:Invoice#pay", "to": "t:Ghost#boo" }
      ]
    }
  ]
}
"#;

pub const CROSS_FLOWS: &str = r#"{
  "flows": [
    {
      "id": "journey:buy",
      "type": "user_journey",
      "steps": [{ "from": "sys:buyer", "to": "ext:pay", "label": "pays" }]
    }
  ]
}
"#;

pub const TICKET: &str = r#"{
  "id": "ABC-1",
  "kind": "ticket",
  "title": "Refunds",
  "status": "in_progress",
  "plan": {
    "nodes": {
      "add": ["t:Invoice#refund", "t:Order"],
      "modify": ["t:Order#place", "t:Gone#x"],
      "remove": ["t:Util"]
    },
    "flows": { "add": ["api:new"], "modify": ["api:place"] }
  },
  "result": null
}
"#;

/// The code: 2 types and 2 callables in orders, 1 type in the shared folder, 1 type and 1
/// callable in billing, 1 type unclaimed.
pub fn write_code(dir: &Path) {
    write(
        dir,
        "services/orders/a.toy",
        "ns orders\ntype t:Order Order pub 9\nfn t:Order#place place pub 5 place() parent=t:Order\n\
         fn t:Order#cancel cancel pub 8 cancel() parent=t:Order\ntype t:Cart Cart pub 10\n",
    );
    write(
        dir,
        "services/orders/shared/s.toy",
        "type t:Shared Shared pub 1\n",
    );
    write(
        dir,
        "services/billing/b.toy",
        "ns billing\ntype t:Invoice Invoice pub 3\nfn t:Invoice#pay pay pub 3 pay() parent=t:Invoice\n",
    );
    write(dir, "lib/u.toy", "type t:Util Util pub 1\n");
}

/// The whole fixture, committed on `main`.
pub fn repo(name: &str) -> PathBuf {
    let dir = init(name);
    write_code(&dir);
    write(&dir, ".arch/system.json", SYSTEM);
    write(&dir, "services/orders/.arch.json", ORDERS_MODULE);
    write(&dir, ".arch/flows/cross.arch.json", CROSS_FLOWS);
    write(&dir, ".arch/tickets/ABC-1.json", TICKET);
    commit_all(&dir, "base");
    dir
}

/// The fixture indexed on `main` in a fresh index folder: (repository, index folder, index).
pub fn indexed(name: &str) -> (PathBuf, PathBuf, Index) {
    let dir = repo(name);
    let at = folder(name);
    let mut idx = Index::open(&at).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    (dir, at, idx)
}

/// Runs `f` with a query over `idx` and the repository at `dir`, with a fresh cache.
pub fn with_query<T>(dir: &Path, idx: &mut Index, f: impl FnOnce(&mut Query<'_>) -> T) -> T {
    let handle = open(dir);
    let mut cache = QueryCache::new();
    let mut q = Query::new(idx, &handle, &mut cache);
    f(&mut q)
}
