import MaelFormal.Runtime

namespace MaelFormal

structure KernelState where
  bundle : BundleIr
  trace : List ToolCall
deriving Repr

def newState (bundle : BundleIr) : KernelState :=
  { bundle := bundle, trace := [] }

def appendEvent (state : KernelState) (event : ToolCall) : KernelState :=
  { state with trace := state.trace ++ [event] }

def decideState (state : KernelState) (event : ToolCall) : Decision :=
  enforce state.bundle state.trace event

end MaelFormal
