//! Prints the servers that the editor's "Import from Minecraft" would offer.
fn main() {
    for inst in mc_exporter_config::import::discover() {
        println!("{} ({})", inst.name, inst.path.display());
        for s in inst.to_servers() {
            println!("  {} -> {}:{}", s.name, s.host, s.port);
        }
    }
}
