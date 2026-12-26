//! `varuna mcp serve`: exposes Varuna's own tools over stdio.

use crate::Result;
use crate::tools::Registry;
use crate::workspace::Workspace;

/// Serve until stdin closes. The caller passes a read-only registry unless the user opted into more.
pub async fn serve_stdio(_registry: Registry, _workspace: Workspace) -> Result<()> {
    todo!("group G")
}
