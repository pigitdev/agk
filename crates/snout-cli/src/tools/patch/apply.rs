use std::path::{Path, PathBuf};

use snout::server::{AiTool, AiToolContext, BoxFuture};
use snout_core::{AgenkitResult, ToolDescriptor};

use super::operation::{PatchInput, PatchOutput, apply_prepared, output_for, prepare_patch};
use crate::tools::fs::changes::FileSnapshots;
use crate::tools::fs::common::canonical_root;

pub const PATCH_APPLY_TOOL_ID: &str = "patch.apply";

#[derive(Clone, Debug)]
pub struct PatchApplyTool {
    root: PathBuf,
}

impl PatchApplyTool {
    pub fn new(root: impl AsRef<Path>) -> AgenkitResult<Self> {
        Ok(Self {
            root: canonical_root(root.as_ref())?,
        })
    }

    pub fn run(&self, input: PatchInput) -> AgenkitResult<PatchOutput> {
        self.apply(input, None)
    }

    fn apply(&self, input: PatchInput, ctx: Option<&AiToolContext>) -> AgenkitResult<PatchOutput> {
        let changes = prepare_patch(&self.root, &input.patch, PATCH_APPLY_TOOL_ID)?;
        let snapshots = ctx.map(|ctx| {
            FileSnapshots::capture(
                ctx,
                &self.root,
                PATCH_APPLY_TOOL_ID,
                changes.iter().flat_map(|change| change.paths()),
            )
        });
        apply_prepared(&changes)?;
        if let Some((ctx, snapshots)) = ctx.zip(snapshots) {
            snapshots.record(ctx, &self.root, PATCH_APPLY_TOOL_ID);
        }
        Ok(output_for(&changes, true))
    }
}

impl AiTool for PatchApplyTool {
    const ID: &'static str = PATCH_APPLY_TOOL_ID;
    type Input = PatchInput;
    type Output = PatchOutput;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor::new(
            PATCH_APPLY_TOOL_ID,
            "Apply a validated structured patch inside the project workspace.",
        )
        .side_effecting()
    }

    fn call(
        &self,
        input: Self::Input,
        ctx: AiToolContext,
    ) -> BoxFuture<'_, AgenkitResult<Self::Output>> {
        Box::pin(async move { self.apply(input, Some(&ctx)) })
    }
}
