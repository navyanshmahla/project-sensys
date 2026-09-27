import Lake
open Lake DSL

package «mael-formal» where
  version := v!"0.1.0"

@[default_target]
lean_lib MaelFormal where
  roots := #[`MaelFormal]
