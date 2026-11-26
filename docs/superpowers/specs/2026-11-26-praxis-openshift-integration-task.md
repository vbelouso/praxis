# Praxis OpenShift Integration Task

Status: proposed task; no implementation work has started.

## Objective

Deploy a Praxis gateway that uses the custom external-to-internal JWT bridge
branch from a private GitHub repository and runs on an OpenShift cluster.

Praxis embeds the Praxis Policy Engine (PPE) through its `policy` filter. PPE
is not deployed as a stand-alone service. The deployment therefore builds
Praxis against the custom PPE revision, packages the resulting gateway as a
container image, and deploys that image to OpenShift.

## Prerequisites

- A private GitHub repository that contains the custom PPE revision.
- A branch or tag that includes the external-to-internal JWT bridge.
- An OpenShift project for the Praxis deployment.
- A container registry that the OpenShift cluster can access.
- A configured Keycloak realm that supports the JWT bridge.
- Network access from the OpenShift project to the Keycloak token endpoint.

## Work Items

### 1. Point Praxis at the custom PPE revision

Update the Praxis repository dependency on PPE so it resolves to the private
GitHub repository and the custom branch or tag.

Use a pinned revision rather than a moving branch for a deployable image. Record
the commit SHA in the deployment notes so the deployed image can be reproduced.

### 2. Build the Praxis gateway image

Build Praxis with the `policy-engine` feature and the outbound HTTP transport
that PPE requires. The build must compile the custom PPE revision from the
private repository.

Push the image to a registry that the OpenShift cluster can pull from.

### 3. Define the OpenShift resources

Create the following resources:

- A `ConfigMap` for `praxis.yaml`.
- A `ConfigMap` for the PPE policy document.
- A `Secret` for the Keycloak client credentials.
- A `Deployment` that runs the Praxis image.
- A `Service` that exposes Praxis inside the cluster.
- A `Route` if external clients must reach Praxis.

Mount `praxis.yaml` and the PPE policy document into the Praxis container.
Point the `policy` filter's `config_path` setting to the mounted policy
document.

### 4. Configure PPE for the Keycloak bridge

Configure the OAuth delegator with:

- The Keycloak token endpoint.
- The `ppe-jwt-bridge` client ID.
- The client secret from the OpenShift `Secret`.
- `subject_import.kind: jwt_bearer`.
- `authorization_server_audience: ppe-jwt-bridge`.
- The downstream audience and required permissions.

Use the PPE `file` secret provider with a mounted Kubernetes Secret volume.
Do not store the client secret directly in the policy document.

### 5. Deploy and verify

Deploy the Praxis image to OpenShift and send a test request through the
gateway. Verify that:

- Praxis starts successfully.
- The route resolves the expected policy.
- The inbound external JWT is accepted.
- PPE imports the external JWT through RFC 7523.
- PPE exchanges the internal token through RFC 8693.
- The delegated token is attached to the upstream request.
- Keycloak records the expected `JWT_AUTHORIZATION_GRANT` and
  `TOKEN_EXCHANGE` events.

## Acceptance Criteria

- The deployed Praxis image uses the custom PPE revision.
- The image is built from a pinned, recorded revision.
- The OpenShift deployment mounts the policy files rather than baking them
  into the image.
- The Keycloak client secret is supplied through an OpenShift Secret.
- One end-to-end request succeeds through the deployed Praxis route.
- Keycloak event logging shows the expected import and exchange events.
- The deployment can be reproduced from the recorded image digest and
  configuration.

## References

- `docs/content/getting-started/use-with-the-gateway.md`
- `docs/content/getting-started/quickstart.md`
- `docs/content/guides/deployment.md`
- `docs/content/guides/identity-delegation.md`
- `docs/content/reference/configuration.md`
