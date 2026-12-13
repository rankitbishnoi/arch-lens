// Prepares the arch-lens JSON Schema for json2ts: `node schema-for-types.mjs <in> <out>`.
//
// A field's doc comment becomes a `description` beside its `$ref`. json2ts folds such a `$ref`
// and its siblings into a new unnamed type, so a named enum is inlined at every use and a type
// used twice comes out twice (`ChangeSet`, `ChangeSet1`). Moving each `$ref` that has siblings
// into a one-item `allOf` keeps both the name and the field's description. The schema itself is
// valid as written; only the copy json2ts reads is rewritten.

import { readFileSync, writeFileSync } from "node:fs";

function wrapRefSiblings(node) {
  if (Array.isArray(node)) {
    node.forEach(wrapRefSiblings);
  } else if (node !== null && typeof node === "object") {
    Object.values(node).forEach(wrapRefSiblings);
    if (typeof node.$ref === "string" && Object.keys(node).length > 1) {
      const ref = node.$ref;
      delete node.$ref;
      node.allOf = [...(node.allOf ?? []), { $ref: ref }];
    }
  }
}

const [input, output] = process.argv.slice(2);
if (!input || !output) {
  console.error("usage: node schema-for-types.mjs <schema.json> <out.json>");
  process.exit(2);
}
const schema = JSON.parse(readFileSync(input, "utf8"));
wrapRefSiblings(schema);
writeFileSync(output, `${JSON.stringify(schema, null, 2)}\n`);
