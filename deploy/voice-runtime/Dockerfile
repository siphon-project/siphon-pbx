# The voice runtime: the process that is every voice bot this PBX runs itself.
#
# Built from this repo rather than pulled, because the code in it is ours and its dependency set is a
# decision recorded here in `requirements.txt`. The base image is pinned by digest, as siphon-sip and
# siphon-rtp are in the compose files, so a rebuild is the same image and a rollback is a real rollback.
#
# **Two shapes.** By default this carries the cloud dialects only — a few hundred megabytes — and is what
# the telephony harness builds and what a deployment pointing every role at a provider wants. With
# `--build-arg WITH_LOCAL_MODELS=1` it also carries the models that run in its own process, which brings
# torch and onnxruntime and takes it into the gigabytes. The Python is identical either way: a runtime
# built without them refuses a brief that asks for one, naming what to rebuild, rather than half-serving a
# call.
#
# glibc rather than musl on purpose: the wheels for the local models are manylinux only, and an image that
# could not grow the local half would be two images instead of one build argument.
FROM python@sha256:7c61056e61ac89e852de05f3dc6fa51a6dd2181797bceed46aa725dd7cb2cd3b

ARG WITH_LOCAL_MODELS=0

# `PYTHONUNBUFFERED` so a container log is a transcript of the call rather than of the last flush.
ENV PYTHONUNBUFFERED=1 \
    PYTHONDONTWRITEBYTECODE=1 \
    PIP_NO_CACHE_DIR=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1

WORKDIR /app

COPY requirements.txt requirements-local.txt /app/

RUN python -m pip install -r /app/requirements.txt && \
    if [ "$WITH_LOCAL_MODELS" = "1" ]; then \
        python -m pip install -r /app/requirements-local.txt; \
    fi

COPY runtime.py transcription.py /app/

# The same uid siphon-pbx runs as, so the secrets volume is readable with the modes init-secrets sets and
# nothing here runs as root.
RUN useradd --uid 10001 --user-group --home-dir /app --no-create-home runtime && \
    chown -R 10001:10001 /app
USER 10001

# Loopback by default. In the shipped stack the runtime shares the telephony namespace, so loopback is how
# the media engine reaches it and how it reaches siphon-pbx — which is what makes "a call's credentials
# travel over loopback" a fact about the deployment rather than a hope. The overlay sets these.
ENV VOICE_RUNTIME_HOST=127.0.0.1 \
    VOICE_RUNTIME_PORT=9101 \
    VOICE_RUNTIME_PBX_URL=http://127.0.0.1:8080 \
    VOICE_RUNTIME_TOKEN_FILE=/secrets/voice_runtime_token

ENTRYPOINT ["python", "/app/runtime.py"]
