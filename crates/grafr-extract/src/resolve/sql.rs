use crate::model::ExtractedFile;
use crate::resolve::language_pack::{LanguagePack, ModuleTarget, WorkspaceRegistries};

pub struct SqlPack;

impl LanguagePack for SqlPack {
    fn family(&self) -> &'static str {
        "sql"
    }

    fn resolve_import(
        &self,
        _current_file: &str,
        _relative_level: usize,
        _module_spec: &str,
        _imported_symbol: Option<&str>,
        _reg: &WorkspaceRegistries<'_>,
    ) -> ModuleTarget {
        ModuleTarget::StdlibOrIgnored
    }
}

pub fn _unused_sql_pack_marker(_file: &ExtractedFile) {}
