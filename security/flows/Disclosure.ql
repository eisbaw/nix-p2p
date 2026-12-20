/**
 * @name Identifier reaches an external disclosure probe
 * @description Pilot for the isolated disclosure-probes crate only.
 * @kind table
 * @id rust/lan-disclosure-probe
 */
import rust
import codeql.rust.dataflow.DataFlow
import codeql.rust.dataflow.TaintTracking

predicate named(Call call, string name) { call.getTargetName() = name }

predicate sourceLabel(string label) { label = ["lan_hash", "lan_path", "proven_hash"] }

predicate sinkLabel(string label) {
  label = ["publish", "publish_verified", "diagnostic", "safe_log", "queued_log",
    "trait_log", "async_log"]
}

predicate sourceNode(string label, DataFlow::Node node) {
  sourceLabel(label) and exists(Call call | named(call, label) and node.asExpr() = call)
}

predicate sinkNode(string label, DataFlow::Node node) {
  sinkLabel(label) and
  exists(Call call | named(call, label) and node.asExpr() = call.getPositionalArgument(0))
}

module DisclosureConfig implements DataFlow::ConfigSig {
  predicate isSource(DataFlow::Node node) { sourceNode(_, node) }

  predicate isSink(DataFlow::Node node) { sinkNode(_, node) }

  // The runtime oracle checks this specific wrapper. A generic store_path
  // call can still expose the input when diagnostics are enabled.
  predicate isBarrier(DataFlow::Node node) {
    exists(Call call | named(call, "default_render") and node.asExpr() = call)
  }

  // A deterministic discovery key can reveal membership.
  predicate isAdditionalFlowStep(DataFlow::Node before, DataFlow::Node after) {
    exists(Call call |
      named(call, "derive_from_signed_nar_hash") and
      before.asExpr() = call.getPositionalArgument(0) and after.asExpr() = call
    )
  }
}

module DisclosureFlow = TaintTracking::Global<DisclosureConfig>;

predicate reaches(string origin, string destination) {
  exists(DataFlow::Node src, DataFlow::Node dst |
    sourceNode(origin, src) and sinkNode(destination, dst) and
    DisclosureFlow::flow(src, dst)
  )
}

// Only resolved endpoints enter the matrix. Missing entries fail the driver.
from string origin, string destination, string observed
where
  sourceNode(origin, _) and sinkNode(destination, _) and
  exists(DataFlow::Node node | DisclosureConfig::isBarrier(node)) and
  (if reaches(origin, destination) then observed = "yes" else observed = "no")
select origin, destination, observed
