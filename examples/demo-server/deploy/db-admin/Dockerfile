# db-admin needs Python and a psql client, nothing else. The script and page
# are mounted, not copied in, so updating them needs no rebuild.
FROM python:3.13-alpine3.24
RUN apk add --no-cache postgresql17-client
USER nobody
WORKDIR /app
CMD ["python3", "/app/db-admin.py"]
