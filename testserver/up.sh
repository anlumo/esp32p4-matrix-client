#!/usr/bin/env bash
# Start the test server on this computer's address in the local network and
# create the accounts @board, @anna and @ben. Passwords: data/accounts.
#
#   ./up.sh            start (keeps the data)
#   ./up.sh --fresh    start with an empty server
#
# Tests on the PC alone do not depend on the WiFi with an address of Docker's own:
#   HOST_IP=10.200.0.1 ./up.sh
# The display needs the address in its network.
set -euo pipefail
cd "$(dirname "$0")"
umask 077

HOST_IP=${HOST_IP:-$(ip -4 route get 1.1.1.1 | sed -n 's/.* src \([0-9.]*\).*/\1/p')}
if [[ ${1:-} == --fresh ]]; then
    docker compose --env-file data/env down 2>/dev/null || true
    rm -rf data
fi
mkdir -p data/synapse

if [[ ! -f data/secrets ]]; then
    for name in LIVEKIT_SECRET AS_TOKEN HS_TOKEN REGISTRATION_SECRET PASSWORD_BOARD PASSWORD_ANNA PASSWORD_BEN; do
        echo "$name=$(head -c 24 /dev/urandom | base64 | tr -dc 'a-z0-9' | head -c 12)$RANDOM$RANDOM$RANDOM$RANDOM"
    done > data/secrets
    # Has to be typed on the glass.
    sed -i 's/^PASSWORD_BOARD=.*/PASSWORD_BOARD=test'"$RANDOM"'/' data/secrets
fi
source data/secrets
printf 'HOST_IP=%s\nUID_GID=%s\nLIVEKIT_SECRET=%s\n' "$HOST_IP" "$(id -u)" "$LIVEKIT_SECRET" > data/env

cat > data/synapse/homeserver.yaml <<EOF
server_name: p4m.test
public_baseurl: http://$HOST_IP:18008/
pid_file: /data/homeserver.pid
listeners:
  - port: 8008
    type: http
    resources: [{names: [client, federation, openid]}]
database: {name: sqlite3, args: {database: /data/homeserver.db}}
media_store_path: /data/media
signing_key_path: /data/signing.key
trusted_key_servers: []
federation_domain_whitelist: []
report_stats: false
enable_registration: false
registration_shared_secret: "$REGISTRATION_SECRET"
serve_server_wellknown: false
extra_well_known_client_content:
  org.matrix.msc4143.rtc_foci:
    - {type: livekit, livekit_service_url: "http://$HOST_IP:16080"}
experimental_features:
  msc3266_enabled: true
  msc4222_enabled: true
  msc4354_enabled: true
  msc4143_enabled: true
  msc4502_enabled: true
  msc4512_enabled: true
app_service_config_files: [/data/app-service.yaml]
max_event_delay_duration: 24h
matrix_rtc:
  transports:
    - type: m.livekit
      url: "ws://$HOST_IP:17880"
      livekit_service_url: "http://$HOST_IP:16080"
rc_login:
  address: {per_second: 10, burst_count: 50}
  account: {per_second: 10, burst_count: 50}
  failed_attempts: {per_second: 10, burst_count: 50}
rc_message: {per_second: 20, burst_count: 200}
rc_room_creation: {per_second: 100, burst_count: 1000}
rc_invites:
  per_room: {per_second: 100, burst_count: 1000}
  per_user: {per_second: 100, burst_count: 1000}
  per_issuer: {per_second: 100, burst_count: 1000}
rc_joins:
  local: {per_second: 100, burst_count: 1000}
EOF

cat > data/synapse/app-service.yaml <<EOF
id: lk-jwt-service
as_token: "$AS_TOKEN"
hs_token: "$HS_TOKEN"
sender_localpart: _lk_jwt_service
namespaces: {users: [{exclusive: false, regex: "@.*:p4m\\\\.test"}]}
url: http://auth:6080
io.element.msc4502.scopes: ["urn:matrix:client:io.element.msc4502:rooms:is_joined"]
io.element.msc4512.proxy_prefix: rtc/livekit
io.element.msc4512.proxy_url: http://auth:6080
EOF

cat > data/livekit.yaml <<EOF
port: 17880
bind_addresses: ["0.0.0.0"]
rtc: {tcp_port: 17881, udp_port: 17882, use_external_ip: false, node_ip: $HOST_IP}
keys: {p4m: $LIVEKIT_SECRET}
room: {auto_create: false}
webhook: {api_key: p4m, urls: ["http://auth:6080/sfu_webhook"]}
EOF

cat > data/element.json <<EOF
{
  "default_server_config": {"m.homeserver": {"base_url": "http://$HOST_IP:18008", "server_name": "p4m.test"}},
  "force_verification": false,
  "features": {"feature_group_calls": true},
  "setting_defaults": {"feature_group_calls": true}
}
EOF
# The containers do not all run as this user.
chmod 755 data
chmod 644 data/livekit.yaml data/element.json data/synapse/app-service.yaml

docker compose --env-file data/env up -d
# These two do not notice a new configuration while they run.
docker compose --env-file data/env restart synapse element
echo -n "waiting for Synapse"
until curl -sf "http://$HOST_IP:18008/_matrix/client/versions" > /dev/null; do
    echo -n .
    sleep 1
done
echo
for user in board anna ben; do
    var="PASSWORD_${user^^}"
    docker compose --env-file data/env exec -T synapse register_new_matrix_user \
        -u "$user" -p "${!var}" --no-admin -c /data/homeserver.yaml http://localhost:8008 2>&1 |
        grep -v "Sending\|already taken" || true
    echo "$user ${!var}"
done > data/accounts
echo "homeserver http://$HOST_IP:18008, Element http://localhost:18081, accounts in testserver/data/accounts"
