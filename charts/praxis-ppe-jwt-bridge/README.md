# Praxis PPE JWT Bridge

This chart deploys a Praxis gateway that embeds the custom PPE
external-to-internal JWT bridge revision.

## Prerequisites

- A published Praxis image built with `integration/ppe-revision.txt`.
- An OpenShift project and apps domain.
- A Keycloak realm configured for JWT Authorization Grant and Token Exchange.
- A Kubernetes Secret containing the `ppe-jwt-bridge` client secret.
- A Kubernetes Secret containing one short-lived external JWT whose only audience is `ppe-jwt-bridge`.

## Install

```sh
helm upgrade --install praxis-jwt-bridge charts/praxis-ppe-jwt-bridge \
  --namespace praxis-jwt-bridge --create-namespace \
  --values charts/praxis-ppe-jwt-bridge/values.example.yaml \
  --set image=quay.io/example/praxis-ppe-jwt-bridge@sha256:... \
  --wait
```

## Verify

```sh
helm test praxis-jwt-bridge --namespace praxis-jwt-bridge --logs
```

Then verify Keycloak events:

```sh
python3 scripts/verify-ppe-jwt-bridge-events.py \
  --keycloak-url https://keycloak.apps.example.org \
  --realm praxis
```
