import SenSysFormal.Runtime

namespace SenSysFormal

/-- Kernel state. The trace is stored newest-first so appending is O(1);
`KernelState.trace` is the chronological view every definition is stated over. -/
structure KernelState where
  bundle : BundleIr
  revTrace : List ToolCall
deriving Repr

def KernelState.trace (state : KernelState) : List ToolCall :=
  state.revTrace.reverse

structure KernelSnapshot where
  bundle : BundleIr
  trace : List ToolCall
deriving Repr

def newState (bundle : BundleIr) : KernelState :=
  { bundle := bundle, revTrace := [] }

def appendEvent (state : KernelState) (event : ToolCall) : KernelState :=
  { state with revTrace := event :: state.revTrace }

def decideState (state : KernelState) (event : ToolCall) : Decision :=
  enforce state.bundle state.trace event

def exportSnapshot (state : KernelState) : KernelSnapshot :=
  { bundle := state.bundle, trace := state.trace }

def importSnapshot (snapshot : KernelSnapshot) : KernelState :=
  { bundle := snapshot.bundle, revTrace := snapshot.trace.reverse }

end SenSysFormal
