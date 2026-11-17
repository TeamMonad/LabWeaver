{{- define "labweaver.s3-nginx" -}}
pid /tmp/nginx.pid;
# Presigned query strings are credentials; never put request URLs in logs.
error_log /dev/null;
events { worker_connections 1024; }
http {
  access_log off;
  server_tokens off;
  client_body_temp_path /tmp/client_temp;
  proxy_temp_path /tmp/proxy_temp;
  fastcgi_temp_path /tmp/fastcgi_temp;
  uwsgi_temp_path /tmp/uwsgi_temp;
  scgi_temp_path /tmp/scgi_temp;
  map $http_origin $cors_origin {
    default "";
    {{ printf "https://%s" .Values.portalHostname | quote }} {{ printf "https://%s" .Values.portalHostname | quote }};
  }
  server {
    listen 8443 ssl;
    ssl_certificate /run/tls/tls.crt;
    ssl_certificate_key /run/tls/tls.key;
    ssl_protocols TLSv1.2 TLSv1.3;
    {{- $store := required "minio.artifacts is required (deployment-site ARTIFACT_STORE)" .Values.minio.artifacts }}
    # Exactly the Resource-issued browser upload keys (presign_browser_upload_exact:
    # images/<id>/upload). MinIO's signature still binds key, length and expiry; the
    # proxy only forwards the exact body. Regex locations win over /artifacts/.
    location ~ {{ printf "^/%s/%simages/[0-9a-f]{32}/upload$" (required "minio.artifacts.bucket is required" $store.bucket) (required "minio.artifacts.objectPrefix is required" $store.objectPrefix) | quote }} {
      if ($request_method !~ ^(PUT|OPTIONS)$) { return 405; }
      add_header Access-Control-Allow-Origin $cors_origin always;
      add_header Access-Control-Allow-Methods "PUT" always;
      add_header Access-Control-Allow-Headers "content-type, if-none-match" always;
      add_header Access-Control-Expose-Headers "ETag" always;
      add_header Access-Control-Max-Age "300" always;
      add_header Vary "Origin" always;
      if ($request_method = OPTIONS) { return 204; }
      proxy_hide_header Access-Control-Allow-Origin;
      proxy_hide_header Access-Control-Allow-Credentials;
      proxy_hide_header Access-Control-Allow-Methods;
      proxy_hide_header Access-Control-Allow-Headers;
      proxy_hide_header Access-Control-Expose-Headers;
      proxy_hide_header Access-Control-Max-Age;
      # Resource's maxObjectBytes, from the same site definition.
      client_max_body_size {{ required "minio.artifacts.maxObjectBytes is required" $store.maxObjectBytes | int64 }};
      client_body_timeout 300s;
      proxy_set_header Host {{ .Values.minio.publicHostname }};
      proxy_set_header Authorization "";
      proxy_set_header Cookie "";
      proxy_ssl_server_name on;
      proxy_ssl_name {{ printf "minio.%s.svc" .Release.Namespace }};
      proxy_ssl_trusted_certificate /run/ca/ca.crt;
      proxy_ssl_verify on;
      proxy_ssl_verify_depth 3;
      proxy_http_version 1.1;
      proxy_buffering off;
      proxy_request_buffering off;
      proxy_send_timeout 3600s;
      proxy_read_timeout 3600s;
      proxy_redirect off;
      proxy_pass {{ printf "https://minio.%s.svc:9000" .Release.Namespace }};
    }
    location /artifacts/ {
      if ($request_method !~ ^(GET|HEAD|OPTIONS)$) { return 405; }
      add_header Access-Control-Allow-Origin $cors_origin always;
      add_header Access-Control-Allow-Credentials "true" always;
      add_header Access-Control-Allow-Methods "GET, HEAD" always;
      add_header Access-Control-Allow-Headers "authorization, content-type, range, if-match, if-none-match" always;
      add_header Access-Control-Expose-Headers "ETag, Content-Length, Content-Range, Accept-Ranges" always;
      add_header Access-Control-Max-Age "300" always;
      add_header Vary "Origin" always;
      if ($request_method = OPTIONS) { return 204; }
      proxy_hide_header Access-Control-Allow-Origin;
      proxy_hide_header Access-Control-Allow-Credentials;
      proxy_hide_header Access-Control-Allow-Methods;
      proxy_hide_header Access-Control-Allow-Headers;
      proxy_hide_header Access-Control-Expose-Headers;
      proxy_hide_header Access-Control-Max-Age;
      proxy_set_header Host {{ .Values.minio.publicHostname }};
      proxy_set_header Authorization "";
      proxy_set_header Cookie "";
      proxy_pass_request_body off;
      proxy_set_header Content-Length "";
      proxy_ssl_server_name on;
      proxy_ssl_name {{ printf "minio.%s.svc" .Release.Namespace }};
      proxy_ssl_trusted_certificate /run/ca/ca.crt;
      proxy_ssl_verify on;
      proxy_ssl_verify_depth 3;
      proxy_http_version 1.1;
      proxy_buffering off;
      proxy_request_buffering off;
      proxy_read_timeout 300s;
      proxy_redirect off;
      proxy_pass {{ printf "https://minio.%s.svc:9000" .Release.Namespace }};
    }
    location / { return 404; }
  }
}
{{- end }}
