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
    "trait_log", "async_log", "independent_log"]
}

predicate sourceNode(string label, DataFlow::Node node) {
  sourceLabel(label) and exists(Call call | named(call, label) and node.asExpr() = call)
}

predicate sinkNode(string label, DataFlow::Node node) {
  sinkLabel(label) and
  exists(Call call | named(call, label) and node.asExpr() = call.getPositionalArgument(0))
}

// Only connect the two endpoints bound by the SAME channel constructor.
// The pilot does not track cloned handles, reassignment, or delivery order.
predicate channelStep(Expr input, Expr output) {
  exists(LetStmt binding, TuplePat pair, MethodCallExpr send, MethodCallExpr receive |
    // Resolve the explicit std path even when the external constructor
    // has no static target in the extracted crate.
    exists(Path path |
      path = binding.getInitializer().(CallExpr).getFunction().(PathExpr).getPath() and
      path.getText() = "channel" and path.getQualifier().getText() = "mpsc" and
      path.getQualifier().getQualifier().getText() = "sync" and
      path.getQualifier().getQualifier().getQualifier().getText() = "std" and
      not path.getQualifier().getQualifier().getQualifier().hasQualifier()
    ) and
    pair = binding.getPat() and pair.getTupleArity() = 2 and
    send.getIdentifier().getText() = "send" and receive.getIdentifier().getText() = "recv" and
    send.getReceiver().(VariableAccess).getVariable().getPat() = pair.getField(0) and
    receive.getReceiver().(VariableAccess).getVariable().getPat() = pair.getField(1) and
    input = send.getPositionalArgument(0) and output = receive
  )
}

// Summaries are specific to the isolated probe crate. Do not treat
// arbitrary renderers, futures or Result values as identity functions.
predicate transform(Expr input, Expr output) {
  exists(MethodCallExpr method |
    method.getIdentifier().getText() = ["to_owned", "to_string", "unwrap"] and
    input = method.getReceiver() and output = method
  )
  or
  exists(Call call |
    named(call, ["derive_from_signed_nar_hash", "store_path", "render", "forward"]) and
    input = call.getAPositionalArgument() and output = call
  )
  or
  exists(AwaitExpr awaited | input = awaited.getExpr() and output = awaited)
  or
  channelStep(input, output)
}

module DisclosureConfig implements DataFlow::ConfigSig {
  predicate isSource(DataFlow::Node node) { sourceNode(_, node) }

  predicate isSink(DataFlow::Node node) { sinkNode(_, node) }

  // The runtime oracle checks this specific wrapper. A generic store_path
  // call can still expose the input when diagnostics are enabled.
  predicate isBarrier(DataFlow::Node node) {
    exists(Call call | named(call, "default_render") and node.asExpr() = call)
  }

  predicate isAdditionalFlowStep(DataFlow::Node before, DataFlow::Node after) {
    transform(before.asExpr(), after.asExpr())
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
select origin, destination, observed,
  count(Expr input, Expr output | channelStep(input, output)) as channels
