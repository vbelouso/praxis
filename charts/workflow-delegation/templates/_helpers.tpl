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
  mountPath: /spiffe-workload-api
  readOnly: true
{{- end -}}
