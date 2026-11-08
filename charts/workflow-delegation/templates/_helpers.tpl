{{- define "wd.name" -}}
{{- .Release.Name | trunc 40 | trimSuffix "-" -}}
{{- end -}}
{{- define "wd.labels" -}}
app.kubernetes.io/name: workflow-delegation
app.kubernetes.io/instance: {{ .Release.Name | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service | quote }}
{{- end -}}
{{- define "wd.praxisHost" -}}
{{- default (printf "%s-praxis-%s.%s" (include "wd.name" .) .Release.Namespace .Values.appsDomain) .Values.route.praxisHost -}}
{{- end -}}
{{- define "wd.orchestratorHost" -}}
{{- default (printf "%s-orchestrator-%s.%s" (include "wd.name" .) .Release.Namespace .Values.appsDomain) .Values.route.orchestratorHost -}}
{{- end -}}
{{- define "wd.masHost" -}}
{{- default (printf "%s-mas-%s.%s" (include "wd.name" .) .Release.Namespace .Values.appsDomain) .Values.route.masHost -}}
{{- end -}}
{{- define "wd.issuer" -}}
{{- printf "%s/realms/%s" .Values.rhbk.baseUrl .Values.rhbk.realm -}}
{{- end -}}
{{- define "wd.security" -}}
allowPrivilegeEscalation: false
readOnlyRootFilesystem: true
runAsNonRoot: true
capabilities:
  drop: [ALL]
{{- end -}}
{{- define "wd.spiffeVolume" -}}
- name: spiffe-workload-api
  csi:
    driver: {{ .Values.spiffe.csiDriver | quote }}
    readOnly: true
{{- end -}}
{{- define "wd.spiffeMount" -}}
- name: spiffe-workload-api
  mountPath: {{ dir .Values.spiffe.socketPath | quote }}
  readOnly: true
{{- end -}}

{{/* Resolve one Operator without adopting another release's Subscription. */}}
{{- define "wd.discoverOperator" -}}
{{- $root := .root -}}
{{- $component := .component -}}
{{- $needed := .needed -}}
{{- $uncovered := false -}}
{{- $settings := index $root.Values.operators $component -}}
{{- $state := $root.Values.discovery.state -}}
{{- $matches := list -}}
{{- if or $needed $settings.enabled -}}
{{- range (lookup "operators.coreos.com/v1alpha1" "Subscription" "" "").items -}}
  {{- if eq .spec.name $settings.package -}}
    {{- $watches := eq $component "identity" -}}
    {{- $sub := . -}}
    {{- range (lookup "operators.coreos.com/v1" "OperatorGroup" .metadata.namespace "").items -}}
      {{- $targets := default list .spec.targetNamespaces -}}
      {{- if or (empty $targets) (has $root.Release.Namespace $targets) -}}{{- $watches = true -}}{{- end -}}
    {{- end -}}
    {{- if $watches -}}{{- $matches = append $matches $sub -}}{{- else -}}{{- $uncovered = true -}}{{- end -}}
  {{- end -}}
{{- end -}}
{{- if and $needed $uncovered (empty $matches) -}}{{- fail (printf "Existing %s Operator does not watch namespace %s" $component $root.Release.Namespace) -}}{{- end -}}
{{- if gt (len $matches) 1 -}}{{- fail (printf "Multiple %s Operator subscriptions found; resolve the overlap" $component) -}}{{- end -}}
{{- $_ := set $settings "enabled" false -}}
{{- if $matches -}}
  {{- $sub := first $matches -}}
  {{- $annotations := default dict $sub.metadata.annotations -}}
  {{- $owned := and (eq (get $annotations "meta.helm.sh/release-name") $root.Release.Name) (eq (get $annotations "meta.helm.sh/release-namespace") $root.Release.Namespace) -}}
  {{- $_ := set $settings "enabled" $owned -}}
  {{- $_ := set $state.operatorOwned $component $owned -}}
  {{- $_ := set $settings "namespace" $sub.metadata.namespace -}}
  {{- $_ := set $settings "channel" $sub.spec.channel -}}
  {{- $_ := set $state.operatorSubscriptions $component (dict "namespace" $sub.metadata.namespace "name" $sub.metadata.name) -}}
  {{- $_ := set $state.messages (printf "%sOperator" $component) (printf "REUSE %s Operator: %s/%s" $component $sub.metadata.namespace $sub.metadata.name) -}}
{{- else if $needed -}}
  {{- $namespace := default $root.Release.Namespace $settings.namespace -}}
  {{- if and (eq $component "rhbk") (ne $namespace $root.Release.Namespace) -}}{{- fail "RHBK Operator namespace must match the release namespace" -}}{{- end -}}
  {{- $groups := (lookup "operators.coreos.com/v1" "OperatorGroup" $namespace "").items | default list -}}
  {{- if $groups -}}{{- fail (printf "Namespace %s already has an OperatorGroup; select an appropriate release namespace" $namespace) -}}{{- end -}}
  {{- $package := lookup "packages.operators.coreos.com/v1" "PackageManifest" $root.Values.operators.catalog.namespace $settings.package -}}
  {{- if not $package -}}{{- fail (printf "Operator package %s not found; use --set discovery.enabled=false for offline rendering" $settings.package) -}}{{- end -}}
  {{- $channel := default $package.status.defaultChannel $settings.channel -}}
  {{- $available := false -}}
  {{- range $package.status.channels -}}{{- if eq .name $channel -}}{{- $available = true -}}{{- end -}}{{- end -}}
  {{- if not $available -}}{{- fail (printf "Operator channel %s is not available for %s" $channel $settings.package) -}}{{- end -}}
  {{- $_ := set $settings "channel" $channel -}}
  {{- $_ := set $settings "enabled" true -}}
  {{- $_ := set $state.operatorSubscriptions $component (dict "namespace" $namespace "name" $settings.package) -}}
  {{- $_ := set $state.messages (printf "%sOperator" $component) (printf "INSTALL %s Operator: %s/%s, channel=%s" $component $namespace $settings.package $channel) -}}
{{- end -}}
{{- else -}}
{{- $_ := set $settings "enabled" false -}}
{{- end -}}
{{- end -}}

{{/* Discovery runs once per render. Hook Jobs handle CRDs created after rendering. */}}
{{- define "wd.discover" -}}
{{- if and .Values.discovery.enabled (not (hasKey .Values.discovery "state")) -}}
{{- $state := dict "messages" dict "operatorOwned" dict "operatorSubscriptions" dict "identityOwned" false "rhbkOwned" false "adminSource" dict "identityInstance" false -}}
{{- $_ := set .Values.discovery "state" $state -}}
{{- if not .Values.appsDomain -}}
  {{- $ingress := lookup "config.openshift.io/v1" "Ingress" "" "cluster" -}}
  {{- if not $ingress -}}{{- fail "Cannot discover OpenShift ingress domain; set appsDomain" -}}{{- end -}}
  {{- $_ := set .Values "appsDomain" $ingress.spec.domain -}}
{{- end -}}
{{- $identity := .Values.prerequisites.identity -}}
{{- $manager := dict -}}
{{- if .Capabilities.APIVersions.Has "operator.openshift.io/v1alpha1/ZeroTrustWorkloadIdentityManager" -}}
{{- $manager = lookup "operator.openshift.io/v1alpha1" "ZeroTrustWorkloadIdentityManager" "" "cluster" -}}
{{- end -}}
{{- $csi := lookup "storage.k8s.io/v1" "CSIDriver" "" .Values.spiffe.csiDriver -}}
{{- $_ := set $identity "enabled" false -}}
{{- if $manager -}}
{{- $_ := set $state "identityInstance" true -}}
  {{- $domain := $manager.spec.trustDomain -}}
  {{- if and .Values.spiffe.trustDomain (ne .Values.spiffe.trustDomain $domain) -}}{{- fail "spiffe.trustDomain differs from the existing SPIFFE instance" -}}{{- end -}}
  {{- $_ := set .Values.spiffe "trustDomain" $domain -}}
  {{- $_ := set $identity "trustDomain" $domain -}}
  {{- $allOwned := true -}}
  {{- $anyOwned := false -}}
  {{- range $kind := list "ZeroTrustWorkloadIdentityManager" "SpireServer" "SpireAgent" "SpiffeCSIDriver" "SpireOIDCDiscoveryProvider" -}}
    {{- $obj := lookup "operator.openshift.io/v1alpha1" $kind "" "cluster" -}}
    {{- if not $obj -}}{{- fail (printf "Existing SPIFFE installation is incomplete: %s/cluster is missing" $kind) -}}{{- end -}}
    {{- $a := default dict $obj.metadata.annotations -}}
    {{- $owned := and (eq (get $a "meta.helm.sh/release-name") $.Release.Name) (eq (get $a "meta.helm.sh/release-namespace") $.Release.Namespace) -}}
    {{- $allOwned = and $allOwned $owned -}}
    {{- $anyOwned = or $anyOwned $owned -}}
    {{- if and (eq $kind "SpireOIDCDiscoveryProvider") (empty $.Values.rhbk.bundleEndpoint) -}}
      {{- $_ := set $.Values.rhbk "bundleEndpoint" (printf "%s/keys" (trimSuffix "/" $obj.spec.jwtIssuer)) -}}
      {{- $_ := set $identity "jwtIssuer" $obj.spec.jwtIssuer -}}
    {{- end -}}
  {{- end -}}
  {{- if and $anyOwned (not $allOwned) -}}{{- fail "SPIFFE resources have mixed Helm ownership; refusing automatic adoption" -}}{{- end -}}
  {{- $_ := set $state "identityOwned" $allOwned -}}
  {{- $_ := set $identity "enabled" $allOwned -}}
  {{- $_ := set $state.messages "spiffe" (printf "REUSE SPIFFE instance: trustDomain=%s" $domain) -}}
{{- else if $csi -}}
  {{- $_ := required "External SPIFFE CSI found: set spiffe.trustDomain" .Values.spiffe.trustDomain -}}
  {{- $_ := required "External SPIFFE CSI found: set rhbk.bundleEndpoint" .Values.rhbk.bundleEndpoint -}}
  {{- $_ := set $state.messages "spiffe" (printf "REUSE external SPIFFE CSI: %s" .Values.spiffe.csiDriver) -}}
{{- else -}}
  {{- range $kind := list "SpireServer" "SpireAgent" "SpiffeCSIDriver" "SpireOIDCDiscoveryProvider" -}}
    {{- if and ($.Capabilities.APIVersions.Has (printf "operator.openshift.io/v1alpha1/%s" $kind)) (lookup "operator.openshift.io/v1alpha1" $kind "" "cluster") -}}{{- fail (printf "Partial SPIFFE installation: %s/cluster exists; refusing to overwrite it" $kind) -}}{{- end -}}
  {{- end -}}
  {{- $_ := set $identity "enabled" true -}}
  {{- $_ := set $state "identityInstance" true -}}
  {{- $_ := set $identity "trustDomain" (default .Values.appsDomain (default .Values.spiffe.trustDomain $identity.trustDomain)) -}}
  {{- $_ := set $identity "jwtIssuer" (default (printf "https://oidc-discovery.%s" .Values.appsDomain) $identity.jwtIssuer) -}}
  {{- $_ := set .Values.spiffe "trustDomain" $identity.trustDomain -}}
  {{- $_ := set .Values.rhbk "bundleEndpoint" (printf "%s/keys" (trimSuffix "/" $identity.jwtIssuer)) -}}
  {{- $_ := set $state.messages "spiffe" "INSTALL SPIFFE instance and CSI driver" -}}
{{- end -}}
{{- include "wd.discoverOperator" (dict "root" . "component" "identity" "needed" $identity.enabled) -}}
{{- if or $manager $identity.enabled -}}{{- $_ := set .Values.spiffe.registration "create" true -}}{{- end -}}
{{- if .Values.spiffe.registration.create -}}
  {{- $registration := dict -}}
  {{- if .Capabilities.APIVersions.Has "spire.spiffe.io/v1alpha1/ClusterSPIFFEID" -}}
    {{- $registration = lookup "spire.spiffe.io/v1alpha1" "ClusterSPIFFEID" "" (printf "%s-%s" (include "wd.name" .) .Release.Namespace) -}}
  {{- end -}}
  {{- $annotations := dig "metadata" "annotations" dict $registration -}}
  {{- $owned := and (eq (get $annotations "meta.helm.sh/release-name") .Release.Name) (eq (get $annotations "meta.helm.sh/release-namespace") .Release.Namespace) -}}
  {{- if and $registration (not $owned) (ne (get $annotations "workflow-delegation.praxis.fast/installation") (printf "%s/%s" .Release.Namespace .Release.Name)) -}}
    {{- fail "Workload registration name already belongs to another installation; choose another release name" -}}
  {{- end -}}
  {{- $_ := set $state "registrationOwned" $owned -}}
  {{- $_ := set $state "registrationExists" (not (empty $registration)) -}}
{{- end -}}

{{- $instances := list -}}
{{- if .Capabilities.APIVersions.Has "k8s.keycloak.org/v2beta1/Keycloak" -}}
{{- $instances = (lookup "k8s.keycloak.org/v2beta1" "Keycloak" "" "").items | default list -}}
{{- end -}}
{{- $matches := list -}}
{{- $ownedMatches := list -}}
{{- range $instances -}}
  {{- $instanceName := .metadata.name -}}
  {{- $hostname := default "" (dig "hostname" "hostname" "" .spec) -}}
  {{- if and $hostname (not (contains "://" $hostname)) -}}{{- $hostname = printf "https://%s" $hostname -}}{{- end -}}
  {{- if not $hostname -}}
    {{- range (lookup "route.openshift.io/v1" "Route" .metadata.namespace "").items -}}
      {{- if and .spec.tls (eq .spec.to.name (printf "%s-service" $instanceName)) -}}{{- $hostname = printf "https://%s" .spec.host -}}{{- end -}}
    {{- end -}}
  {{- end -}}
  {{- $selected := and (or (empty $.Values.discovery.rhbk.instanceName) (eq .metadata.name $.Values.discovery.rhbk.instanceName)) (or (empty $.Values.discovery.rhbk.namespace) (eq .metadata.namespace $.Values.discovery.rhbk.namespace)) -}}
  {{- if and $selected (or (empty $.Values.rhbk.baseUrl) (eq (trimSuffix "/" $.Values.rhbk.baseUrl) $hostname)) -}}
    {{- $candidate := dict "object" . "url" $hostname -}}
    {{- $matches = append $matches $candidate -}}
    {{- $a := default dict .metadata.annotations -}}
    {{- if or (and (eq (get $a "meta.helm.sh/release-name") $.Release.Name) (eq (get $a "meta.helm.sh/release-namespace") $.Release.Namespace)) (eq (get $a "workflow-delegation.praxis.fast/installation") (printf "%s/%s" $.Release.Namespace $.Release.Name)) -}}{{- $ownedMatches = append $ownedMatches $candidate -}}{{- end -}}
  {{- end -}}
{{- end -}}
{{- if $ownedMatches -}}{{- $matches = $ownedMatches -}}{{- end -}}
{{- if gt (len $matches) 1 -}}{{- fail "Multiple RHBK instances found; select discovery.rhbk.instanceName and namespace, or rhbk.baseUrl" -}}{{- end -}}
{{- $rhbk := .Values.prerequisites.rhbk -}}
{{- $_ := set $rhbk "enabled" false -}}
{{- if $matches -}}
  {{- $candidate := first $matches -}}
  {{- $instance := $candidate.object -}}
  {{- $_ := required "Cannot discover the RHBK HTTPS hostname; set rhbk.baseUrl" $candidate.url -}}
  {{- $_ := set .Values.rhbk "baseUrl" $candidate.url -}}
  {{- $a := default dict $instance.metadata.annotations -}}
  {{- $owned := and (eq (get $a "meta.helm.sh/release-name") .Release.Name) (eq (get $a "meta.helm.sh/release-namespace") .Release.Namespace) -}}
  {{- $hookOwned := eq (get $a "workflow-delegation.praxis.fast/installation") (printf "%s/%s" .Release.Namespace .Release.Name) -}}
  {{- $_ := set $rhbk "enabled" (or $owned $hookOwned) -}}
  {{- if or $owned $hookOwned -}}
    {{- $_ := set $rhbk "hostname" (trimPrefix "https://" $candidate.url) -}}
  {{- end -}}
  {{- $_ := set $state "rhbkOwned" $owned -}}
  {{- $_ := set $state "rhbkInstance" (dict "name" $instance.metadata.name "namespace" $instance.metadata.namespace) -}}
  {{- $_ := set $state "adminSource" (dict "name" (printf "%s-initial-admin" $instance.metadata.name) "namespace" $instance.metadata.namespace) -}}
  {{- $_ := set $state.messages "rhbk" (printf "REUSE RHBK instance: %s/%s, URL=%s" $instance.metadata.namespace $instance.metadata.name $candidate.url) -}}
{{- else if .Values.rhbk.baseUrl -}}
  {{- if .Values.discovery.rhbk.instanceName -}}{{- fail "The selected RHBK instance does not match rhbk.baseUrl" -}}{{- end -}}
  {{- $_ := set $state.messages "rhbk" (printf "REUSE explicit RHBK endpoint: %s" .Values.rhbk.baseUrl) -}}
{{- else -}}
  {{- if .Values.discovery.rhbk.instanceName -}}{{- fail "The selected RHBK instance was not found" -}}{{- end -}}
  {{- $_ := set $rhbk "enabled" true -}}
  {{- $_ := set $rhbk "hostname" (default (printf "%s-rhbk.%s" .Release.Name .Values.appsDomain) $rhbk.hostname) -}}
  {{- $_ := set .Values.rhbk "baseUrl" (printf "https://%s" $rhbk.hostname) -}}
  {{- $_ := set $state "rhbkInstance" (dict "name" (printf "%s-rhbk" .Release.Name) "namespace" .Release.Namespace) -}}
  {{- $_ := set $state "adminSource" (dict "name" (printf "%s-rhbk-initial-admin" .Release.Name) "namespace" .Release.Namespace) -}}
  {{- $_ := set $state.messages "rhbk" (printf "INSTALL RHBK and PostgreSQL: %s/%s-rhbk" .Release.Namespace .Release.Name) -}}
{{- end -}}
{{- include "wd.discoverOperator" (dict "root" . "component" "rhbk" "needed" $rhbk.enabled) -}}
{{- end -}}
{{- end -}}

{{/* Quote data for a shell argument, including embedded single quotes. */}}
{{- define "wd.shellQuote" -}}
{{- printf "'%s'" (replace "'" "'\"'\"'" (toString .)) -}}
{{- end -}}
