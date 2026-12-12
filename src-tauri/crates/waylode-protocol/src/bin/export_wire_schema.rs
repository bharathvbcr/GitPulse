//! Exports the canonical `waylode-protocol` wire JSON Schema bundle to stdout.

fn main() {
    println!("{}", waylode_protocol::wire::export_wire_schema_json());
}
