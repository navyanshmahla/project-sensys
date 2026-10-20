import Lake
open Lake DSL

package «sensys-formal» where
  version := v!"0.1.0"

@[default_target]
lean_lib SenSysFormal where
  roots := #[`SenSysFormal]
