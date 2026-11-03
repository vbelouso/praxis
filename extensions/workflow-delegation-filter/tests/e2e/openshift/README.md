# OpenShift Workflow Delegation Installation

Install the integration environment with Helm, then run the ACME Agent acceptance Job. The Job drives INITIATE, ACQUIRE, and REVOKE through the Orchestrator and Praxis. Agent B runs after the initiating access token expires.

This environment is a PoC. Praxis uses restart-destructive in-memory delegation stores. The optional RHBK and database installation uses one instance of each service. These settings validate the delegation lifecycle and do not provide production high availability.

## Installation Paths

Select the installation path that matches the cluster:

| Existing resources | Installation path |
| --- | --- |
| A suitable RHBK instance and SPIFFE services | Reuse the services and install the application chart. Realm bootstrap creates a dedicated realm. |
| RHBK Operator, without a suitable instance | Install the optional prerequisite chart to create RHBK and PostgreSQL, then install the application chart. |
| No RHBK Operator or instance | Install the optional operator chart, wait for the Operator, install prerequisites, then install the application chart. |

An RHBK instance can be reused even if an Operator does not manage it. Operator presence alone does not identify an instance or establish permission to create realms.

The installation uses three charts:

- [workflow-delegation](../../../../../charts/workflow-delegation) manages application workloads, configuration, routes, realm bootstrap, and the acceptance Job.
- [workflow-delegation-prerequisites](../../../../../charts/workflow-delegation-prerequisites) optionally creates RHBK, PostgreSQL, and identity-service custom resources.
- [workflow-delegation-operators](../../../../../charts/workflow-delegation-operators) optionally installs Operators through OpenShift Lifecycle Manager (OLM).

Operator installation and operand installation use separate Helm releases. The Operator CRDs and controllers must be ready before Helm installs their custom resources. Helm dependencies alone do not establish that readiness boundary.

## Requirements

Use Helm 3 or Helm 4, an authenticated `oc` context, Python 3, and `jq`. Workload images must be accessible from the cluster. Building the images also requires the repository build dependencies and Podman or Docker.

The reused RHBK instance must support Standard Token Exchange, renewable requested token types, and the `federated-jwt` client authenticator with the SPIFFE identity provider. Realm bootstrap checks the authenticator before importing the realm. The realm binds the Praxis client to its workload SPIFFE ID.

SPIFFE requires a ready CSI driver, Workload API, and OIDC discovery endpoint. The cluster must register the Praxis, Orchestrator, and ACME Agent service accounts. The default chart uses service-account identities of the following form:

```text
spiffe://<trust-domain>/ns/<namespace>/sa/<release>-praxis
spiffe://<trust-domain>/ns/<namespace>/sa/<release>-orchestrator
spiffe://<trust-domain>/ns/<namespace>/sa/<release>-acme-agent
```

Use a release name of at most 40 characters. Existing identity policies can register these workloads. Otherwise, set `spiffe.registration.create=true` to create a namespace- and release-scoped `ClusterSPIFFEID`. Creating that cluster-scoped resource requires the corresponding cluster permissions.

The HTTPS Route certificates for RHBK, SPIFFE discovery, Praxis, and the Orchestrator must be trusted by the workload images. The chart does not disable certificate validation. Pulling Red Hat images requires the applicable registry access.

## Preparing Images

From the repository root, build and publish the Praxis image:

```sh
make image QUAY_NAMESPACE=<registry-namespace> TAG=<version>
podman push quay.io/<registry-namespace>/praxis-workflow-delegation:<version>
```

Build and publish the ACME test workload image:

```sh
podman build -f extensions/workflow-delegation-filter/tests/e2e/app/Containerfile -t quay.io/<registry-namespace>/workflow-delegation-a2a:<version> extensions/workflow-delegation-filter/tests/e2e/app
podman push quay.io/<registry-namespace>/workflow-delegation-a2a:<version>
```

Use Docker instead of Podman for these commands when required. `make image` selects Podman when available and Docker otherwise. Set both image references in the application values file. Use immutable tags or digests for shared runs. For private images, create a registry Secret in the application namespace and list its name under `imagePullSecrets` in the application and prerequisite values files.

## Reusing an Existing RHBK Instance

Discover Operator-managed instances when the Keycloak CRD is installed:

```sh
oc get keycloaks.k8s.keycloak.org --all-namespaces
```

Select the instance explicitly when the cluster has more than one. Confirm its HTTPS hostname and administrative Secret. If an Operator does not manage the instance, obtain those settings from its administrator.

Create the application namespace:

```sh
oc create namespace workflow-delegation
```

Place an administrative Secret named `rhbk-admin` in this namespace. Realm bootstrap reads its `username` and `password` keys. The Secret must belong to an account that can inspect authenticator providers and create realms. The chart does not discover or export administrator passwords to a local configuration file.

For an Operator-generated initial-admin Secret, copy only its credential keys into the application namespace:

```sh
oc get secret <instance>-initial-admin --namespace <rhbk-namespace> -o json | jq '{apiVersion:"v1",kind:"Secret",metadata:{name:"rhbk-admin",namespace:"workflow-delegation"},type:"Opaque",data:{username:.data.username,password:.data.password}}' | oc apply -f -
```

Create the separate test caller Secret without putting its password in Helm values or command-line arguments:

```bash
umask 077
credential_dir=$(mktemp -d)
printf '%s' acme-agent > "${credential_dir}/username"
python3 -c 'import secrets,sys; from pathlib import Path; Path(sys.argv[1]).write_text(secrets.token_urlsafe(32))' "${credential_dir}/password"
oc create secret generic workflow-caller --namespace workflow-delegation --from-file=username="${credential_dir}/username" --from-file=password="${credential_dir}/password"
rm -r "${credential_dir}"
```

The bootstrap and acceptance Jobs reference this Secret. Changing the Secret does not rotate credentials in an already-created realm. The test user and its password grant are isolated to the PoC realm. The Job uses that password to obtain the initiating token; production initiating credentials are provided by the application's authentication flow.

Copy [values.example.yaml](values.example.yaml) to a local file outside the repository. Set the image references, apps domain, trust domain, RHBK base URL, and SPIFFE bundle endpoint. Keep the realm name unique to this installation.

Install the application chart from the repository root:

```sh
helm upgrade --install workflow charts/workflow-delegation --namespace workflow-delegation --values /path/to/workflow-values.yaml --wait --timeout 15m
```

The post-install Job creates the realm, scopes, clients, test user, and renewable exchange configuration. It records the release identity in realm attributes. Repeating installation checks the recorded owner and configuration fingerprint. It does not reconcile manual realm changes or rotate caller credentials. It refuses an unowned realm or a changed configuration instead of overwriting it. Use a new realm name when changing realm policy.

To reuse an already configured realm, set `rhbk.bootstrap.enabled=false`. This mode does not require an administrative Secret. Confirm that its client ID, service-account SPIFFE ID, target audiences, scopes, and caller credentials match the chart configuration.

## Creating an Instance Through an Existing Operator

Skip this section when reusing an instance. Ensure that the Operator watches the application namespace.

Create the `rhbk-database` Secret in that namespace with `username` and `password` keys. Use the same file-based Secret procedure as for the caller, with a database username such as `keycloak` and a separate random password.

Copy [prerequisites-values.example.yaml](prerequisites-values.example.yaml) outside the repository. The Operator selects its matching RHBK image by default. Set `rhbk.image` only when a custom compatible image is required. Select an Operator version that provides the required delegation capabilities. Set the hostname and storage class when the cluster has no default storage class.

```sh
helm upgrade --install workflow-infra charts/workflow-delegation-prerequisites --namespace workflow-delegation --values /path/to/prerequisites-values.yaml --wait --timeout 15m
oc wait --namespace workflow-delegation --for=condition=Ready keycloak/workflow-infra-rhbk --timeout=15m
```

The Operator supplies the administrative Secret `workflow-infra-rhbk-initial-admin`. Set `rhbk.bootstrap.adminSecret` to that name in the application values file. Set `rhbk.baseUrl` to the new HTTPS Route, then follow the application installation procedure.

The database uses a persistent volume. Existing realm data and administrator credentials survive RHBK pod replacement. The chart does not configure database backups or high availability.

## Installing Missing Operators and Identity Services

Skip any Operator or service that already exists. Cluster-wide identity installation requires cluster-admin access and must not replace an existing `cluster` identity configuration.

Copy [operators-values.example.yaml](operators-values.example.yaml) outside the repository. Select an RHBK channel offered by the cluster catalog:

```sh
oc get packagemanifest rhbk-operator --namespace openshift-marketplace -o jsonpath='{.status.channels[*].name}'
```

Set `rhbk.channel` in that values file. Set `identity.enabled=true` only when the identity Operator is absent. Create its namespace before installation when enabled:

```sh
oc create namespace zero-trust-workload-identity-manager
```

Install the selected Operators:

```sh
helm upgrade --install workflow-operators charts/workflow-delegation-operators --namespace workflow-delegation --create-namespace --values /path/to/operators-values.yaml
```

The PoC example selects automatic InstallPlan approval. Wait for the selected Operator deployments and CRDs:

```sh
oc get installplans --namespace workflow-delegation
oc patch installplan <plan> --namespace workflow-delegation --type merge --patch '{"spec":{"approved":true}}'
oc wait --for=condition=Established crd/keycloaks.k8s.keycloak.org --timeout=10m
oc wait --namespace workflow-delegation --for=condition=Available deployment --all --timeout=10m
```

If cluster policy requires manual approval, set `installPlanApproval=Manual` and approve the plans before waiting. For the identity Operator, wait for `zerotrustworkloadidentitymanagers.operator.openshift.io` and the identity Operator deployment before installing its operands.

To create missing SPIFFE services, set `identity.enabled=true` in the prerequisite values file. Set the trust domain, cluster name, HTTPS JWT issuer, and storage settings. The chart creates the manager, SPIRE Server, SPIRE Agent, CSI driver, and OIDC discovery configuration. Those resources use the Operator's cluster-scoped `cluster` names.

Install the prerequisite chart and wait for the SPIRE Server, Agent, CSI driver, and OIDC discovery workloads to become ready in the identity namespace. Then install the application chart. Set `spiffe.registration.create=true` if no existing workload registration policy covers the release.

## Validating the Chart

Validate the configured chart before deployment:

```sh
helm lint --strict charts/workflow-delegation --values /path/to/workflow-values.yaml
helm template workflow charts/workflow-delegation --namespace workflow-delegation --values /path/to/workflow-values.yaml > /tmp/workflow-rendered.yaml
oc apply --dry-run=server --namespace workflow-delegation -f /tmp/workflow-rendered.yaml
```

The server dry run requires the namespace and relevant CRDs to exist. Helm linting and rendering do not validate live API admission, registry access, or RHBK feature support. The rendered bootstrap configuration contains no administrator or caller passwords.

## Running the Acceptance Flow

Run the ACME Agent Job:

```sh
helm test workflow --namespace workflow-delegation --logs --timeout 15m
```

The chart gives Token_A a 120-second lifetime and execution credentials a 45-second lifetime by default. The Job obtains Token_A, contacts the Orchestrator, waits for the asynchronous workflow, and exits unsuccessfully if the lifecycle acceptance checks fail. Praxis validates fresh JWT-SVIDs for workflow operations and injects only target credentials into downstream requests.

A short wrapper performs the application upgrade and live acceptance flow with the same values file:

```sh
extensions/workflow-delegation-filter/tests/e2e/openshift/scripts/run-e2e.sh /path/to/workflow-values.yaml
```

Set `HELM_RELEASE`, `E2E_NAMESPACE`, and `E2E_CONTEXT` to select another release and namespace. The wrapper pins both commands to the same context and does not install or modify Operators.

## Collecting Evidence and Troubleshooting

Inspect failures with these commands:

```sh
oc get pods,jobs,routes --namespace workflow-delegation
oc logs job/workflow-bootstrap --namespace workflow-delegation
oc logs job/workflow-acme-agent --namespace workflow-delegation
```

The bootstrap hook deletes its Job after success and retains it after failure. The acceptance Job remains until the next `helm test` or explicit deletion. The acceptance Job waits up to `spiffe.registration.waitSeconds` for SPIFFE registration, then starts the flow. Failed attempts retry within the Job deadline.

Collect per-workload logs and structured evidence after a successful run:

```sh
python3 extensions/workflow-delegation-filter/tests/e2e/openshift/scripts/collect-evidence.py --release workflow --namespace workflow-delegation
python3 extensions/workflow-delegation-filter/tests/e2e/openshift/scripts/verify-run.py
```

When using a custom `rhbk.requesterClientId`, pass the same value to the verifier with `--requester-client-id`.

The collector creates owner-only evidence files and does not export Kubernetes Secrets. Raw token capture defaults to `false`. The verifier reports unavailable signature checks when raw tokens are absent. For an isolated signature-verification run, set `test.captureTokens=true`, upgrade the release, run the acceptance flow again, and collect evidence. Those logs then contain Bearer credentials; restrict and delete them after analysis. Signature verification requires the Python `cryptography` package.

The [recorded integration results](integration-results.md) describe an earlier live run. They do not establish that this Helm installation has passed a live cluster run.

## Removing the Installation

Remove the application release and the retained test Job:

```sh
helm uninstall workflow --namespace workflow-delegation
oc delete job workflow-acme-agent --namespace workflow-delegation --ignore-not-found
```

The RHBK realm is created through Admin REST and is not deleted by Helm. Caller and administrator Secrets supplied before installation also remain. Remove the dedicated realm through RHBK administration only after confirming its ownership attributes.

Optional Operator and prerequisite releases have independent lifecycles. Remove them only when the cluster no longer needs their services. Database PVCs remain after StatefulSet removal; removing a database PVC destroys its stored realm data.
