/**
 * @name Identifier reaches an external disclosure probe
 * @description Pilot for the isolated disclosure-probes crate only.
 * @kind path-problem
 * @problem.severity recommendation
 * @id rust/lan-disclosure-probe
 */
import rust
import codeql.rust.dataflow.DataFlow
import codeql.rust.dataflow.TaintTracking

bindingset[name]
predicate named(CallExpr call, string name) {
  exists(string path |
    path = call.getStaticTarget().(Function).getCanonicalPath() and
    (path = name or path.suffix(path.length() - name.length() - 2) = "::" + name)
  )
}

module DisclosureConfig implements DataFlow::ConfigSig {
  predicate isSource(DataFlow::Node node) {
    exists(CallExpr call |
      named(call, ["lan_hash", "lan_path", "proven_hash"]) and node.asExpr().getExpr() = call
    )
  }

  predicate isSink(DataFlow::Node node) {
    exists(CallExpr call |
      named(call, ["publish", "publish_verified", "diagnostic", "safe_log", "queued_log",
        "trait_log", "async_log"]) and
      node.asExpr().getExpr() = call.getArg(0)
    )
  }

  // The runtime oracle checks this specific wrapper. A generic store_path
  // call can still expose the input when diagnostics are enabled.
  predicate isBarrier(DataFlow::Node node) {
    exists(CallExpr call | named(call, "default_render") and node.asExpr().getExpr() = call)
  }

  // A deterministic discovery key can reveal membership.
  predicate isAdditionalFlowStep(DataFlow::Node before, DataFlow::Node after) {
    exists(CallExpr call |
      named(call, "derive_from_signed_nar_hash") and
      before.asExpr().getExpr() = call.getArg(0) and after.asExpr().getExpr() = call
    )
  }
}

module DisclosureFlow = TaintTracking::Global<DisclosureConfig>;

import DisclosureFlow::PathGraph

from DisclosureFlow::PathNode src, DisclosureFlow::PathNode dst
where DisclosureFlow::flowPath(src, dst)
select dst.getNode(), src, dst, "A $@ reaches a disclosure probe.", src.getNode(), src.getNode().toString()
