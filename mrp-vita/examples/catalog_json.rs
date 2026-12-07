//! Print the native catalog contract without loading any game into the runtime.
//! cargo run --example catalog_json -- dist/games
use mrp_vita_host::catalog::Catalog;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = std::env::args_os().nth(1).ok_or("usage: catalog_json GAMES_DIRECTORY")?;
    let catalog = Catalog::scan(directory)?;
    println!("{}", serde_json::to_string_pretty(catalog.games())?);
    Ok(())
}
