# Praxis PPE JWT Bridge

This chart deploys a Praxis gateway that validates an external JWT, exchanges it
for a downstream JWT through Keycloak, and forwards the resulting request to an
upstream service.

## Overview

The deployment uses:

- Praxis as the gateway.
- PPE for JWT validation and OAuth delegation.
- Keycloak as the identity provider and token exchange server.
- An echo upstream for the end-to-end test.

## Prerequisites

- OpenShift CLI (`oc`) logged in to the target cluster.
- Helm 3.
- Podman or Docker, if you need to build and push the image.
- Access to a Quay repository that can host the Praxis image.
- An existing Keycloak instance reachable from OpenShift.
- Permissions to create a realm, clients, and client secrets in Keycloak.
- Permissions to create a namespace, Secrets, Deployments, Services, and Routes
  in OpenShift.

## Validated image

The currently validated image is:

```text
quay.io/vbelouso/praxis-jwt-bridge@sha256:8b8566cbf65243db677739df1d3e55221b7b27b870a16fa2b0c54e7d9917e213
```

The equivalent tag is:

```text
quay.io/vbelouso/praxis-jwt-bridge:78aff715c17edaa1cb4a11031087bbc98653a518
```

Use the digest when sharing the image with others.

## Keycloak resources

The chart includes a repeatable realm import:

```text
charts/praxis-ppe-jwt-bridge/files/keycloak-realm.json
```

Create or verify the realm with:

```sh
./scripts/bootstrap-ppe-jwt-bridge-keycloak.sh
```

The script:

1. Checks whether the `ppe-jwt-bridge` realm already exists.
2. Creates the realm, clients, client role, and client scope when absent.
3. Leaves an existing realm untouched.

It does **not** install Keycloak.

The realm import does not contain client secrets. Keycloak generates those
secrets, and `scripts/prepare-ppe-jwt-bridge-secrets.py` retrieves them later.

The imported realm contains:

- JWT Authorization Grant.
- Standard Token Exchange.
- A `read` client role on `ppe-downstream`.
- A `read` client scope mapped to that role.

It also creates these clients:

| Client | Purpose |
| --- | --- |
| `ppe-external-issuer` | Issues the external JWT consumed by Praxis. |
| `ppe-jwt-bridge` | Performs the downstream token exchange. |
| `ppe-downstream` | Defines the downstream audience and `read` permission. |

The external JWT must have exactly one audience:

```text
ppe-jwt-bridge
```

The downstream token must target:

```text
ppe-downstream
```

The `ppe-jwt-bridge` client must have the `read` permission for the downstream
audience.

## Kubernetes Secrets

The deployment expects two Secrets in the target namespace:

```text
ppe-jwt-bridge-client
  client-secret: <Keycloak client secret for ppe-jwt-bridge>

external-jwt
  external-jwt: <short-lived JWT whose only audience is ppe-jwt-bridge>
```

Do not store these values in Git.

## Automated end-to-end deployment

Run the realm import and deployment together:

```sh
./scripts/bootstrap-ppe-jwt-bridge-keycloak.sh

IMAGE=quay.io/vbelouso/praxis-jwt-bridge@sha256:8b8566cbf65243db677739df1d3e55221b7b27b870a16fa2b0c54e7d9917e213 \
SKIP_BUILD=1 \
SKIP_PUSH=1 \
./scripts/deploy-ppe-jwt-bridge.sh
```

This command:

1. Detects the OpenShift apps domain.
2. Detects the existing Keycloak route.
3. Creates or updates the Kubernetes Secrets.
4. Deploys Praxis and the echo upstream.
5. Runs the end-to-end test.
6. Verifies the Keycloak events.

## Step-by-step deployment

Set the environment variables:

```sh
export NAMESPACE=ppe-jwt-bridge
export KEYCLOAK_NAMESPACE=daboogie-keycloak
export KEYCLOAK_ROUTE=keycloak
export REALM=ppe-jwt-bridge
export DOWNSTREAM_AUDIENCE=ppe-downstream
export IMAGE=quay.io/vbelouso/praxis-jwt-bridge@sha256:8b8566cbf65243db677739df1d3e55221b7b27b870a16fa2b0c54e7d9917e213
```

Create the namespace:

```sh
oc new-project "$NAMESPACE"
```

Prepare the Kubernetes Secrets:

```sh
python3 scripts/prepare-ppe-jwt-bridge-secrets.py \
  --keycloak-namespace "$KEYCLOAK_NAMESPACE" \
  --keycloak-route "$KEYCLOAK_ROUTE" \
  --realm "$REALM" \
  --target-namespace "$NAMESPACE"
```

Deploy Praxis:

```sh
helm upgrade --install ppe-jwt-bridge charts/praxis-ppe-jwt-bridge \
  --namespace "$NAMESPACE" \
  --values charts/praxis-ppe-jwt-bridge/values.example.yaml \
  --set image="$IMAGE" \
  --set appsDomain="$(oc get ingress.config.openshift.io cluster -o jsonpath='{.spec.domain}')" \
  --set route.host="$NAMESPACE.$(oc get ingress.config.openshift.io cluster -o jsonpath='{.spec.domain}')" \
  --set ppe.issuer="https://$(oc get route "$KEYCLOAK_ROUTE" -n "$KEYCLOAK_NAMESPACE" -o jsonpath='{.spec.host}')/realms/$REALM" \
  --set ppe.downstreamAudience="$DOWNSTREAM_AUDIENCE" \
  --wait
```

## Dedicated test step

The deployment script also runs these checks. Use the commands below when you
want to rerun only the tests.

Run the Helm test:

```sh
helm test ppe-jwt-bridge \
  --namespace "$NAMESPACE" \
  --logs
```

Expected output:

```text
PASS: Praxis attached the delegated bearer token
```

Verify the Keycloak events:

```sh
python3 scripts/verify-ppe-jwt-bridge-events.py \
  --keycloak-url "https://$(oc get route "$KEYCLOAK_ROUTE" -n "$KEYCLOAK_NAMESPACE" -o jsonpath='{.spec.host}')" \
  --realm "$REALM"
```

Expected output:

```text
PASS: Keycloak recorded the JWT import and token exchange events
```

## Configuration

The main configuration file is:

```text
charts/praxis-ppe-jwt-bridge/values.example.yaml
```

It controls:

- The Praxis image.
- The OpenShift apps domain and Route host.
- The upstream Service and port.
- The Keycloak issuer, audience, client ID, and client Secret.
- The downstream audience and required permissions.
- Whether the echo upstream and test Job are enabled.

The chart renders two ConfigMaps:

```text
/etc/praxis/config.yaml
/etc/praxis/ppe-policy.yaml
```

They are mounted into the Praxis container. Do not edit the rendered
ConfigMaps directly; edit the chart values instead.

## Troubleshooting

If the Praxis pod is not ready, check:

```sh
oc get pods -n "$NAMESPACE"
oc logs deployment/ppe-jwt-bridge-praxis -n "$NAMESPACE"
```

If the Helm test fails, check:

```sh
oc logs job/ppe-jwt-bridge-test -n "$NAMESPACE"
```

If Keycloak event verification fails, confirm that the realm and clients exist
and that token exchange is enabled.
