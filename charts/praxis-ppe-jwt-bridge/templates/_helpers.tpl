{{- define "ppejwt.name" -}}
{{- .Release.Name | trunc 40 | trimSuffix "-" -}}
{{- end -}}

{{- define "ppejwt.labels" -}}
app.kubernetes.io/name: praxis-ppe-jwt-bridge
app.kubernetes.io/instance: {{ .Release.Name | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service | quote }}
{{- end -}}

{{- define "ppejwt.host" -}}
{{- default (printf "%s-praxis-%s.%s" (include "ppejwt.name" .) .Release.Namespace .Values.appsDomain) .Values.route.host -}}
{{- end -}}
