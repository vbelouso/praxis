# Workflow Delegation Helm Chart

Install the OpenShift demo environment with Helm, then run the ACME Agent acceptance Job. The Job drives INITIATE, ACQUIRE, and REVOKE through the Orchestrator and Praxis. Agent B runs after the initiating access token expires.

This environment is a PoC. Praxis uses restart-destructive in-memory delegation stores. The optional RHBK and database installation uses one instance of each service. These settings validate the delegation lifecycle and do not provide production high availability.

The chart deploys published images. It does not compile Praxis or the Rust extension. For local binary execution with existing identity services, use the [local Praxis integration guide](../../integration/README.md).

## Installation Paths

Select the installation path that matches the cluster:

| Existing resources | Installation path |
| --- | --- |
| A suitable RHBK instance and SPIFFE services | Reuse the services and install the application chart. Realm bootstrap creates a dedicated realm. |
| RHBK Operator, without a suitable instance | Enable the RHBK prerequisite, wait for the instance, then enable the application. |
| No RHBK Operator or instance | Enable the RHBK Operator, wait for readiness, enable prerequisites, then enable the application. |

An RHBK instance can be reused even if an Operator does not manage it. Operator presence alone does not identify an instance or establish permission to create realms.

The [workflow-delegation chart](Chart.yaml) manages the installation through one values file and one Helm release. The chart contains the following components:

- `operators` optionally installs missing Operators through OpenShift Lifecycle Manager (OLM). This component is disabled by default.
- `prerequisites` optionally creates RHBK, PostgreSQL, and identity-service custom resources. This component is disabled by default.
- `application` manages workloads, configuration, routes, realm bootstrap, and the acceptance Job. This component is enabled by default.

Operator CRDs and controllers must be ready before Helm installs their custom resources. For a new environment, upgrade the same release in stages. Keep enabled Operator and prerequisite settings in the values file for every later upgrade. Disabling a previously installed component removes its Helm-managed resources.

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

## Container Images

Set `images.praxis` to a published Praxis image that includes the workflow delegation extension. Set `images.app` to the published ACME demo workload image. Use the full repository commit SHA used to build each image as its tag. Replace `<commit-sha>` in [values.example.yaml](values.example.yaml) with that value. The `make image` and `make a2a-image` targets default to `git rev-parse HEAD`.

For source builds, refer to the [Praxis image build instructions](../../integration/README.md#building-a-container-image) and the [ACME workload build instructions](../../demo/app/README.md). Image compilation is separate from Helm installation.

For private images, create a registry Secret in the release namespace and list its name under `imagePullSecrets`. Both the application and optional RHBK installation use this setting.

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

Use the same [values.example.yaml](values.example.yaml) file for every stage. Set `prerequisites.rhbk.enabled=true`, select the hostname, and configure storage when the cluster has no default storage class. The Operator selects its matching RHBK image by default. Set `prerequisites.rhbk.image` only when a custom compatible image is required.

Keep `operators.rhbk.enabled=false` when reusing an installed Operator. Disable the application temporarily while creating the instance:

```sh
helm upgrade --install workflow charts/workflow-delegation \
--namespace workflow-delegation --create-namespace \
--values /path/to/workflow-values.yaml --set application.enabled=false \
--wait --timeout 15m
oc wait --namespace workflow-delegation --for=condition=Ready \
keycloak/workflow-rhbk --timeout=15m
```

The Operator supplies the `workflow-rhbk-initial-admin` administrative Secret. Set `rhbk.bootstrap.adminSecret` to that name. Set `rhbk.baseUrl` to the new HTTPS Route. Prepare the caller Secret as described earlier, then run the application installation command without the temporary `application.enabled=false` override.

The database uses a persistent volume. Existing realm data and administrator credentials survive RHBK pod replacement. The chart does not configure database backups or high availability.

## Installing Missing Operators and Identity Services

Skip any Operator or service that already exists. Cluster-wide identity installation requires cluster-admin access and must not replace an existing `cluster` identity configuration.

In the same values file, set `operators.rhbk.enabled=true` when the RHBK Operator is absent. Select a channel offered by the cluster catalog:

```sh
oc get packagemanifest rhbk-operator --namespace openshift-marketplace \
-o jsonpath='{.status.channels[*].name}'
```

Set `operators.rhbk.channel` to that channel. The RHBK Operator namespace defaults to the Helm release namespace and must match it when the chart creates an RHBK instance. Set `operators.identity.enabled=true` only when the identity Operator is absent. Create its namespace before installation when enabled:

```sh
oc create namespace zero-trust-workload-identity-manager
```

Install the selected Operators while temporarily disabling the application and prerequisite resources:

```sh
helm upgrade --install workflow charts/workflow-delegation \
--namespace workflow-delegation --create-namespace \
--values /path/to/workflow-values.yaml \
--set application.enabled=false \
--set prerequisites.rhbk.enabled=false \
--set prerequisites.identity.enabled=false
```

The chart defaults to automatic InstallPlan approval for the PoC. Wait for the selected Operator deployments and CRDs:

```sh
oc get installplans --namespace workflow-delegation
oc wait --for=condition=Established crd/keycloaks.k8s.keycloak.org --timeout=10m
oc wait --namespace workflow-delegation --for=condition=Available deployment --all --timeout=10m
```

If cluster policy requires manual approval, set `operators.installPlanApproval=Manual` and approve the plans before waiting:

```sh
oc patch installplan <plan> --namespace workflow-delegation \
--type merge --patch '{"spec":{"approved":true}}'
```

For the identity Operator, wait for the `zerotrustworkloadidentitymanagers.operator.openshift.io` CRD and the identity Operator deployment before installing its operands.

To create missing SPIFFE services, set `prerequisites.identity.enabled=true`. Set its trust domain, cluster name, HTTPS JWT issuer, and storage settings. The chart creates the manager, SPIRE Server, SPIRE Agent, CSI driver, and OIDC discovery configuration. These resources use the Operator's cluster-scoped `cluster` names.

Enable the desired prerequisites in the values file, then upgrade the release with only the application disabled:

```sh
helm upgrade --install workflow charts/workflow-delegation \
--namespace workflow-delegation --values /path/to/workflow-values.yaml \
--set application.enabled=false --wait --timeout 15m
```

Wait for the RHBK instance and the SPIRE Server, Agent, CSI driver, and OIDC discovery workloads to become ready. Then run the application installation command without temporary overrides. Set `spiffe.registration.create=true` if no existing workload registration policy covers the release.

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

The acceptance Job remains until the next `helm test` or explicit deletion. The Job waits up to `spiffe.registration.waitSeconds` for SPIFFE registration before starting the flow. Failed attempts retry within the Job deadline.

For the repository acceptance wrapper, evidence collection, and recorded results, refer to the [OpenShift demo guide](../../demo/openshift/README.md). These tools are optional and are not required to install the chart.

## Inspecting the Installation

Inspect workloads and failed bootstrap Jobs:

```sh
oc get pods,jobs,routes --namespace workflow-delegation
oc logs job/workflow-bootstrap --namespace workflow-delegation
oc logs job/workflow-acme-agent --namespace workflow-delegation
```

The bootstrap hook deletes its Job after success and retains it after failure. The [recorded integration results](../../demo/openshift/integration-results.md) describe an earlier live run and do not establish that this chart has passed a live cluster run.

## Removing the Installation

Uninstalling the release removes its application workloads, Operator Subscriptions and OperatorGroups, and prerequisite resources. Confirm that shared services do not depend on those resources before removing the release and retained test Job:

```sh
helm uninstall workflow --namespace workflow-delegation
oc delete job workflow-acme-agent --namespace workflow-delegation --ignore-not-found
```

The RHBK realm is created through Admin REST and is not deleted by Helm. Caller and administrator Secrets supplied before installation also remain. Remove the dedicated realm through RHBK administration only after confirming its ownership attributes.

OLM-created ClusterServiceVersions and Operator deployments are not Helm-managed resources and can require separate administrator cleanup. Reused external Operators and services remain outside the release. Database PVCs remain after StatefulSet removal; removing a database PVC destroys its stored realm data. If this release manages RHBK, removing the database PVC also removes the stored realm.
