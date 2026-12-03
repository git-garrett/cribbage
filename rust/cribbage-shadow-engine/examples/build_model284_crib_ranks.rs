use std::path::Path;
fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 2 {
        return Err("usage: build_model284_crib_ranks ASSET_DIRECTORY OUTPUT".into());
    }
    cribbage_shadow_engine::model284_crib_ranks::build(Path::new(&args[0]), Path::new(&args[1]))
}
