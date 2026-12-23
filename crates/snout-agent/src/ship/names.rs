/// The tool that commits work and takes it out for review.
pub const SHIP_TOOL: &str = "ship";
/// The `_meta` key of a finished `ship` call's [`ShipReport`](super::ShipReport).
pub const SHIP_REPORT_META: &str = "_snout/shipReport";
/// ACP: a ship as it stands now, a [`ShipStatus`](super::ShipStatus).
pub const SHIP_STATUS_EVENT: &str = "_snout/ship/status";
/// ACP: answer a ship's card. Params: `sessionId`, `id`, `card`, `choice`
/// from 1.
pub const SHIP_ANSWER_REQUEST: &str = "_snout/ship/answer";
/// ACP: pause a ship at work, or carry on one that isn't. Params:
/// `sessionId`, `id`.
pub const SHIP_PAUSE_REQUEST: &str = "_snout/ship/pause";
/// ACP: stop watching for good. The branch and pull request stay. Params:
/// `sessionId`, `id`.
pub const SHIP_STOP_REQUEST: &str = "_snout/ship/stop";
/// ACP: send a finding of the review back with the person's words. Params:
/// `sessionId`, `id`, `finding` (an index), `words`.
pub const SHIP_REPLY_REQUEST: &str = "_snout/ship/reply";
/// ACP: change the pull request's title and body. Params: `sessionId`, `id`,
/// `title`, `body`.
pub const SHIP_EDIT_REQUEST: &str = "_snout/ship/edit";
/// ACP: what the ship changes against its base. Params: `sessionId`, `id`.
/// Result: `diff`.
pub const SHIP_DIFF_REQUEST: &str = "_snout/ship/diff";
/// ACP: switch the checkout back to the base branch and bring it up to date.
/// Params: `sessionId`, `id`.
pub const SHIP_BACK_REQUEST: &str = "_snout/ship/back";
