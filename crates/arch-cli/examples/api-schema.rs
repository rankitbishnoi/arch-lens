//! Prints the JSON Schema of the web API, for `make types`.

fn main() {
    print!("{}", arch_cli::service::api_schema());
}
