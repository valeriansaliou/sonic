#!/usr/bin/env bash

# Copyright: 2024–2026, Rémi Bardon <remi@remibardon.name>
# License: Mozilla Public License v2.0 (MPL v2.0)

# This script is used to start and stop OpenTelemetry collectors.
#
# To add support for a new collector:
#
# - Add it to the 'SERVICE DEFINITIONS' section (taking inspiration from other definitions)
# - Add it to the 'MAIN LOGIC' section
# - Add an `exporter` in <./otel-collector-config.yaml>
# - Add the exporter to the desired `pipeline`s in <./otel-collector-config.yaml>

# ===== INIT =====

# Configure the script to exit when a command fails.
set -e

: ${SELF:="$(basename $0)"}

: ${SCRIPTS_ROOT:="$(dirname $(dirname $0))"}
export SCRIPTS_ROOT
for f in colors log die; do
  source "${SCRIPTS_ROOT:?}"/util/"${f:?}".sh
done

# ===== DOCS =====

description() {
  if [ -n "${ACTION-}" ]; then
    description-"${ACTION:?}"
  else
    printf "$(SELF="${SELF:?} start" description-start)\n"
    echo ''
    printf "$(SELF="${SELF:?} stop" description-stop)\n"
  fi
}
description-start() {
  cat <<EOF
${I_BOLD}Start one or more OpenTelemetry collector(s).${I_RESET}
EOF
}
description-stop() {
  cat <<EOF
${I_BOLD}Stop one or more OpenTelemetry collector(s).${I_RESET}
EOF
}

usage() {
  if [ -n "${ACTION-}" ]; then
    usage-"${ACTION:?}"
  else
    printf "$(SELF="${SELF:?} start" usage-start)\n"
    echo ''
    printf "$(SELF="${SELF:?} stop" usage-stop)\n"
  fi
}
usage-start() {
  cat <<EOF
Syntax:
  ${SELF} [SERVICE...] [--new]
    Where SERVICE is one of: ${SERVICES[@]}.
    Default: ${SERVICES[0]}

Usage:
  You want to start any collector (default: $(service-name "${SERVICES[0]}")):
    ${SELF%' --'}
  You want to start $(service-name jaeger):
    ${SELF:?} jaeger
  You want to (re)start $(service-name jaeger) and delete existing data:
    ${SELF:?} jaeger --new
  You want to start both $(service-name jaeger) and $(service-name zipkin):
    ${SELF:?} jaeger zipkin

Options:
  Behavior options:
    --new
      Use brand new containers (i.e. do not reuse existing containers).

$(usage-misc-options)
EOF
}
usage-stop() {
  cat <<EOF
Syntax:
  ${SELF} [SERVICE...] [--rm]
    Where SERVICE is one of: ${SERVICES[@]}.

Usage:
  You want to stop all running telemetry collectors:
    ${SELF%' --'}
  You want to stop $(service-name jaeger):
    ${SELF:?} jaeger
  You want to stop $(service-name jaeger) and delete the container:
    ${SELF:?} jaeger --rm
  You want to stop both $(service-name jaeger) and $(service-name zipkin):
    ${SELF:?} jaeger zipkin

Options:
  Behavior options:
    --rm
      Delete containers after stopping them.

$(usage-misc-options)
EOF
}
usage-misc-options() {
  cat <<EOF
  Miscellaneous options:
    --help
      Explains what the command does and how to use it.
    --dry-run
      Do a dry run (i.e. print what would be executed instead of running it).
    --debug
      Log debug messages when running the script.
    --trace
      Log tracing messages when running the script.
EOF
}

help() {
  if [ -n "${ACTION-}" ]; then
    printf "$(description)\n"
    echo ''
    printf "$(usage)\n"
  else
    help-start
    echo ''
    help-stop
  fi
  exit 0
}
help-start() {
  ( ACTION=start SELF="${SELF:?} start"; help )
}
help-stop() {
  ( ACTION=stop SELF="${SELF:?} stop"; help )
}

# ===== CONSTANTS =====

SONIC_OTEL_DOCKER_NETWORK=sonic-otel-net-local
declare -a SERVICES=()
declare -A SERVICE_NAMES=() CONTAINER_NAMES=() UI_PORTS=()

# ===== HELPER FUNCTIONS =====

service-name() {
  local service_id="${1:?"Expecting a service ID (container name)."}"
  echo "${SERVICE_NAMES[${service_id}]:-"'${service_id}'"}"
}
container-name() {
  local service_id="${1:?"Expecting a service ID (container name)."}"
  echo "${CONTAINER_NAMES[${service_id}]:-"${service_id}"}"
}
ui-port() {
  local service_id="${1:?"Expecting a service ID (container name)."}"
  echo "${UI_PORTS[${service_id}]:?"Missing value for key '${service_id}' in 'UI_PORTS'."}"
}
ui-hyperlink() {
  local service_id="${1:?"Expecting a service ID (container name)."}"
  local ui_port="$(ui-port "${service_id}")"

  format_hyperlink() {
    if [ "$#" -ne 2 ]; then
      log_warn "$(format_code format_hyperlink) expects 2 arguments. Got $#." >&2
      printf '%s' '<invalid_hyperlink>'
    fi
    printf "\033]8;;%s\033\\%s\033]8;;\033\\" "$2" "$1"
  }

  format_hyperlink http://localhost:"${ui_port}" http://localhost:"${ui_port}"
}

container-id() {
  docker ps -a -q -f name="${1:?}"
}
container-running() {
  docker ps -q -f name="${1:?}" | grep -q .
}

start-container() {
  local service_id="${1:?"Expecting a service ID (container name)."}"
  local service_name="$(service-name "${service_id}")"
  local container_name="$(container-name "${service_id}")"
  local ui_port="$(ui-port "${service_id}")"
  local image_name="${2:?"Expecting the Docker image name to use for ${service_name}."}"
  shift 2

  if (( ${DELETE_EXISTING:-0} )); then
    ( DOCKER_RM=1 WARN_DELETE=1; stop-container "${service_id}" )
  fi

  if container-running "${container_name}"; then
    # CASE: Container already running.
    log_debug "${service_name} is already running."
  elif local container_id="$(container-id "${container_name}")"; [ -n "${container_id:-}" ]; then
    # CASE: Container already exists.
    log_debug "${service_name} already exists."

    if [ -n "${SONIC_OTEL_DOCKER_NETWORK:-}" ]; then
      local sonic_network_id="$({ docker network inspect "${SONIC_OTEL_DOCKER_NETWORK:?}" 2>/dev/null || :; } | jq -r ".[0].Id")"

      # FIX: https://github.com/prose-im/prose-pod-api/issues/334
      if [[ "${sonic_network_id:-null}" == 'null' ]]; then
        log_info "Network '${SONIC_OTEL_DOCKER_NETWORK:?}' does not exist. Please run 'task local:run -- [args...] +telemetry' first."
        die
      fi

      local jaeger_network_id="$(docker inspect "${container_id}" | jq -r ".[0].NetworkSettings.Networks[\"${SONIC_OTEL_DOCKER_NETWORK:?}\"].NetworkID")"

      # FIX: https://github.com/prose-im/prose-pod-api/issues/334
      if [[ "${jaeger_network_id:-null}" == 'null' ]]; then
        log_debug "Reconnecting ${service_name} to Docker network '${SONIC_OTEL_DOCKER_NETWORK:?}'…"
        docker network connect "${SONIC_OTEL_DOCKER_NETWORK:?}" "${container_id}"
      elif [[ "${jaeger_network_id:?}" != "${sonic_network_id:?}" ]]; then
        log_debug "Network '${SONIC_OTEL_DOCKER_NETWORK:?}' ID changed, reconnecting…"
        docker network disconnect "${SONIC_OTEL_DOCKER_NETWORK:?}" "${container_id}"
        docker network connect "${SONIC_OTEL_DOCKER_NETWORK:?}" "${container_id}"
      fi
    fi

    docker start "${container_id}" 2>/dev/null
  else
    docker run -d \
      --name "${container_name}" \
      -p "${ui_port}:${ui_port}" \
      ${SONIC_OTEL_DOCKER_NETWORK:+--network "${SONIC_OTEL_DOCKER_NETWORK:?}" --network-alias "${service_id}"} \
      "$@" \
      "${image_name}"
  fi
}
stop-container() {
  local service_id="${1:?"Expecting a service ID (container name)."}"
  local service_name="$(service-name "${service_id}")"

  local container_id="$(container-id "${service_id}")"

  if container-running "${service_id}"; then
    docker stop "${container_id}"
    log_success "${service_name} stopped successfully."
  else
    log_success "${service_name} already stopped."
  fi

  if (( ${DOCKER_RM:-0} )); then
    if [ -n "${container_id:-}" ]; then
      if (( ${WARN_DELETE:-0} )); then
        log_warn "${service_name} container already exists, deleting it…"
      fi
      docker rm "${container_id}"
      log_success "${service_name} container deleted successfully."
    else
      log_success "${service_name} container already deleted."
    fi
  fi
}

start-container-group() {
  local service_id="${1:?"Expecting a service ID (container name)."}"
  local service_name="$(service-name "${service_id}")"
  local container_name="$(container-name "${service_id}")"
  local compose_file="${2:?"Expecting a path to the Compose configuration file to use for ${service_name}."}"
  shift 2

  if (( ${DELETE_EXISTING:-0} )); then
    ( DOCKER_RM=1 WARN_DELETE=1; stop-container-group "${service_id}" "${compose_file}" )
  fi

  if container-running "${service_id}"; then
    # CASE: Container already running.
    log_debug "${service_name} is already running."
  elif local container_id="$(container-id "${container_name}")"; [ -n "${container_id:-}" ]; then
    # CASE: Container already exists.
    log_debug "${service_name} already exists."
    docker compose -f "$compose_file" start
  else
    docker compose -f "$compose_file" up -d ${DELETE_EXISTING+--force-recreate --remove-orphans}
    if [ -n "${SONIC_OTEL_DOCKER_NETWORK:-}" ]; then
      docker network connect "${SONIC_OTEL_DOCKER_NETWORK:?}" "${container_name}" --alias "${service_id}"
    fi
  fi
}
stop-container-group() {
  local service_id="${1:?"Expecting a service ID (container name)."}"
  local service_name="$(service-name "${service_id}")"
  local compose_file="${2:?"Expecting a path to the Compose configuration file to use for ${service_name}."}"

  if container-running "${service_id}"; then
    docker compose -f "$compose_file" stop
    log_success "${service_name} stopped successfully."
  else
    log_success "${service_name} already stopped."
  fi

  if (( ${DOCKER_RM:-0} )); then
    if [ -n "$(container-id "${service_id}")" ]; then
      if (( ${WARN_DELETE:-0} )); then
        log_warn "${service_name} container group already exists, deleting it…"
      fi
      docker compose -f "$compose_file" down
      log_success "${service_name} container group deleted successfully."
    else
      log_success "${service_name} container group already deleted."
    fi
  fi
}

# ===== SERVICE DEFINITIONS =====

# https://github.com/jaegertracing/jaeger
SERVICES+=(jaeger)
SERVICE_NAMES[jaeger]=Jaeger
UI_PORTS[jaeger]=16686
AVAILABLE_SERVICES+=(jaeger)
start-jaeger() {
  start-container jaeger jaegertracing/all-in-one:1.76.0

  log_success "The $(service-name jaeger) web UI is available at $(ui-hyperlink jaeger)."
}
stop-jaeger() {
  stop-container jaeger
}

# https://github.com/openzipkin/zipkin
# See also [zipkin/docker/examples/docker-compose.yml at master · openzipkin/zipkin](https://github.com/openzipkin/zipkin/blob/master/docker/examples/docker-compose.yml).
SERVICES+=(zipkin)
SERVICE_NAMES[zipkin]=Zipkin
# Both Zipkin UI and HTTP API.
UI_PORTS[zipkin]=9411
AVAILABLE_SERVICES+=(zipkin)
start-zipkin() {
  # NOTE: Environment settings are documented here:
  #   https://github.com/openzipkin/zipkin/blob/master/zipkin-server/README.md#environment-variables
  # NOTE: `JAVA_OPTS`: see https://github.com/openzipkin/zipkin/issues/3786.
  start-container zipkin openzipkin/zipkin-slim:3.5.0 \
    --env STORAGE_TYPE=mem \
    --env JAVA_OPTS=-XX:UseSVE=0

  log_success "The $(service-name zipkin) web UI is available at $(ui-hyperlink zipkin)."
}
stop-zipkin() {
  stop-container zipkin
}

# https://github.com/SigNoz/signoz
SERVICES+=(signoz)
SERVICE_NAMES[signoz]=SigNoz
CONTAINER_NAMES[signoz]=signoz-otel-collector
UI_PORTS[signoz]=3301
if [ -n "${SIGNOZ_DIR:-}" ]; then
  AVAILABLE_SERVICES+=(signoz)
fi
start-signoz() {
  log_info "Starting $(service-name signoz). It might take a while, so stay around!"
  start-container-group signoz "${SIGNOZ_COMPOSE_FILE:?}"

  log_success "The $(service-name signoz) web UI is available at $(ui-hyperlink signoz)."
}
stop-signoz() {
  stop-container-group signoz "${SIGNOZ_COMPOSE_FILE:?}"
}

# https://github.com/grafana/docker-otel-lgtm
# See also [An OpenTelemetry backend in a Docker image: Introducing grafana/otel-lgtm | Grafana Labs](https://grafana.com/blog/2024/03/13/an-opentelemetry-backend-in-a-docker-image-introducing-grafana/otel-lgtm/).
SERVICES+=(otel-lgtm)
UI_PORTS[otel-lgtm]=3000
AVAILABLE_SERVICES+=(otel-lgtm)
start-otel-lgtm() {
  # NOTE: `OTEL_METRIC_EXPORT_INTERVAL`: see [An OpenTelemetry backend in a Docker image: Introducing grafana/otel-lgtm | Grafana Labs](https://grafana.com/blog/2024/03/13/an-opentelemetry-backend-in-a-docker-image-introducing-grafana/otel-lgtm/#send-opentelemetry-signals).
  start-container otel-lgtm grafana/otel-lgtm:0.9.1 \
    --env OTEL_METRIC_EXPORT_INTERVAL=500

  log_success "The $(service-name otel-lgtm) web UI (Grafana) is available at $(ui-hyperlink otel-lgtm)."
  log_info "Username: 'admin', password: 'admin'."
  log_warn "It might take about a minute for $(service-name otel-lgtm) to start. Check its logs or wait a bit before making requests."
}
stop-otel-lgtm() {
  stop-container otel-lgtm
}

# ===== ARGUMENT PARSING =====

unset ACTION

ARGS_=()
for arg in "$@"; do
  case $arg in
    --rm) DOCKER_RM=1 ;;
    --new) DELETE_EXISTING=1 ;;
    --help) help ;;
    --dry-run) export DRY_RUN=1 ;;
    --debug) export LOG_DEBUG=1 ;;
    *)
      if ! [ -v ACTION ]; then
        ACTION="$arg"
        # Add action suffix to `SELF` if invoked directly (i.e. not through `task`).
        if ! [[ "$SELF" =~ ^task ]]; then
          SELF="${SELF:?} ${ACTION:?}"
        fi
      else
        ARGS_+=("$arg")
      fi
      ;;
  esac
done
# Update command args so we can then list test names.
set -- "${ARGS_[@]}"
unset ARGS_

# Recompute log levels.
source "${SCRIPTS_ROOT:?}"/util/log.sh

if [ "$#" == 0 ]; then
  case "${ACTION}" in
    start)
      log_info "No service name passed, using $(service-name "${AVAILABLE_SERVICES[0]}") as a default."
      set -- "${AVAILABLE_SERVICES[0]}"
      ;;
    stop)
      log_info 'No service name passed, stopping all services.'
      set -- "${AVAILABLE_SERVICES[@]}"
      ;;
  esac
fi

# ===== MAIN LOGIC =====

for arg in "$@"; do
  case $arg in
    jaeger) "${ACTION}"-jaeger ;;
    zipkin) "${ACTION}"-zipkin ;;
    signoz)
      # NOTE: This isn’t top-level so the script only crashes if
      #   the user wants to use SigNoz but `SIGNOZ_DIR` is undefined.
      SIGNOZ_COMPOSE_FILE="${SIGNOZ_DIR:?}/deploy/docker/docker-compose.yaml"
      "${ACTION}"-signoz
      ;;
    otel-lgtm|lgtm) "${ACTION}"-otel-lgtm ;;
    *) die "Unknown service: '$arg'. Supported: ${SERVICES[@]}." ;;
  esac
done
