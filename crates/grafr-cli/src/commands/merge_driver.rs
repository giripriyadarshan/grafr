use std::path::PathBuf;

use clap::Args;
use grafr_core::merge_driver::merge_rdf_files;

#[derive(Debug, Args)]
pub struct MergeDriverArgs {
    /// Common ancestor RDF version (`%O`)
    pub base: PathBuf,

    /// Current branch RDF version (`%A`, overwritten in place with merge result)
    pub ours: PathBuf,

    /// Other branch RDF version (`%B`)
    pub theirs: PathBuf,

    /// Optional repository-relative target path hint (`%P`, e.g. `.grafr/vocabulary.ttl`)
    pub path_hint: Option<PathBuf>,
}

pub fn run(args: MergeDriverArgs) -> anyhow::Result<()> {
    match merge_rdf_files(
        &args.base,
        &args.ours,
        &args.theirs,
        args.path_hint.as_deref(),
    ) {
        Ok(_) => Ok(()),
        Err(err) => {
            eprintln!("grafr merge-driver: {err}");
            // Git custom merge drivers must exit with a non-zero code < 128 to signal a merge conflict.
            std::process::exit(1);
        }
    }
}
