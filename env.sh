#!/usr/bin/env bash
# Source this file before manual Cargo/tool invocations. Scripts may supply
# MRP_ENV_TARGET as a scoped profile basename; explicit environment wins.
_mrp_project_environment() {
  local root default_target
  root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)" || return
  default_target="${1:-mrp-vita-check-target}"
  export MRP_PROJECT_ROOT="$root"

  # Do not replace explicitly selected toolchain homes or require local tools.
  if [[ -z "${CARGO_HOME:-}" && -d "$root/.tools/cargo" ]]; then
    export CARGO_HOME="$root/.tools/cargo"
  fi
  if [[ -z "${RUSTUP_HOME:-}" && -d "$root/.tools/rustup" ]]; then
    export RUSTUP_HOME="$root/.tools/rustup"
  fi
  if [[ -n "${CARGO_HOME:-}" && -d "$CARGO_HOME/bin" ]]; then
    case ":$PATH:" in
      *":$CARGO_HOME/bin:"*) ;;
      *) export PATH="$CARGO_HOME/bin:$PATH" ;;
    esac
  fi
  if [[ -d "$root/.tools/bun/bin" ]]; then
    case ":$PATH:" in
      *":$root/.tools/bun/bin:"*) ;;
      *) export PATH="$root/.tools/bun/bin:$PATH" ;;
    esac
  fi

  export TMPDIR="${TMPDIR:-$root/.work-data/tmp}"
  # A sourced default is not an explicit override: native/JIT scripts must still
  # select their own preserved caches after a user has sourced this file.
  if [[ -z "${CARGO_TARGET_DIR:-}" ||
        ( -n "${MRP_DEFAULT_CARGO_TARGET_DIR:-}" &&
          "$CARGO_TARGET_DIR" == "$MRP_DEFAULT_CARGO_TARGET_DIR" ) ]]; then
    export CARGO_TARGET_DIR="$root/.work-data/legacy-tmp/$default_target"
    export MRP_DEFAULT_CARGO_TARGET_DIR="$CARGO_TARGET_DIR"
  else
    export CARGO_TARGET_DIR
    unset MRP_DEFAULT_CARGO_TARGET_DIR
  fi
  mkdir -p -- "$TMPDIR"
}

if _mrp_project_environment "${MRP_ENV_TARGET:-mrp-vita-check-target}"; then
  unset -f _mrp_project_environment
else
  unset -f _mrp_project_environment
  return 1 2>/dev/null || exit 1
fi
