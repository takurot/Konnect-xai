use super::*;
pub(super) fn schema() -> serde_json::Value { json!({"type":"object","properties":{"properties":{"type":"object","properties":{}}}}) }
#[derive(Debug)] pub(super) struct SymbolEdit;
#[derive(Debug)] pub(super) struct SymbolEditPlan;
impl SymbolEdit { pub(super) fn from_args(_: &serde_json::Value) -> Result<Self, CallToolResult> { Ok(Self) } }
impl SymbolEditPlan { pub(super) fn candidate(&self) -> &str { "" } }
pub(super) fn plan_edit(_: &str, _: &str, _: &SymbolEdit) -> anyhow::Result<Result<SymbolEditPlan, CallToolResult>> { Ok(Ok(SymbolEditPlan)) }
pub(super) fn commit(_: &Path, _: &str, _: &SymbolEditPlan) -> anyhow::Result<()> { Ok(()) }
pub(super) fn published(_: &Path, _: &SymbolEditPlan, _: Result<String, konnect_sexp::SexpError>) -> Result<(), CallToolResult> { Ok(()) }
pub(super) async fn handle_edit_library_symbol(_: &serde_json::Value, _: &ToolContext) -> anyhow::Result<CallToolResult> { Ok(CallToolResult::error("stub")) }
