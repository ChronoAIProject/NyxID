"""Bounded checks for the disposable CI MongoDB, never a production URI."""

import json
import resource
import re
import sys
import subprocess
import threading
from time import sleep

from ci_resources import command_output, read_optional, snapshot


CONTAINER = "nyxid-test-mongodb"
PROBE_TIMEOUT = 5
CHECK_ATTEMPTS = 3
RETRY_DELAY = 1
HEALTH_INTERVAL = 15


class MongoContainerExited(RuntimeError):
    """Docker confirmed the container stopped; retrying cannot make it healthy."""


def docker_output(*arguments):
    try:
        result = subprocess.run(["docker", *arguments], capture_output=True,
                                text=True, timeout=PROBE_TIMEOUT)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise RuntimeError("test MongoDB probe unavailable or timed out") from error
    if result.returncode:
        # Do not print argv, environment, or arbitrary Docker stderr.
        raise RuntimeError("test MongoDB probe failed")
    return result.stdout.strip()


class MongoTestRuntime:
    def __init__(self, container=CONTAINER, port=27017):
        self.container = container
        self.port = port
        # The periodic monitor and final check can overlap at process exit.
        # Serialize complete checks so they never launch competing mongosh probes.
        self._check_lock = threading.Lock()

    def check(self):
        # Require consecutive failures within this bounded check. A successful
        # retry clears the incident, including the final check of a green shard.
        with self._check_lock:
            for attempt in range(CHECK_ATTEMPTS):
                try:
                    self._check_once()
                    return
                except MongoContainerExited:
                    raise
                except RuntimeError as error:
                    if attempt + 1 == CHECK_ATTEMPTS:
                        raise RuntimeError(
                            f"test MongoDB unavailable after {CHECK_ATTEMPTS} consecutive probes: {error}"
                        ) from error
                    sleep(RETRY_DELAY)

    def _check_once(self):
        try:
            state = json.loads(docker_output("inspect", self.container, "--format", "{{json .State}}"))
        except (ValueError, TypeError) as error:
            raise RuntimeError("test MongoDB container state is invalid") from error
        if not isinstance(state, dict) or not isinstance(state.get("Running"), bool):
            raise RuntimeError("test MongoDB container state is invalid")
        if not state["Running"]:
            raise MongoContainerExited(
                f"test MongoDB exited: oom_killed={state.get('OOMKilled')}, exit_code={state.get('ExitCode')}"
            )
        result = docker_output(
            "exec", self.container, "mongosh", "--port", str(self.port), "--quiet", "--eval",
            'const h=db.adminCommand({hello:1}); '
            'if(h.ok!==1 || !h.isWritablePrimary || !h.setName) quit(1); print("ready")',
        )
        if result != "ready":
            raise RuntimeError("test MongoDB is not a writable replica-set primary")

    def preflight(self):
        # Report host and Docker VM separately: a container OOM flag alone does
        # not establish whether the VM or the host exhausted memory or disk.
        return {
            "host": snapshot(),
            "host_macos": {
                "memory_and_swap": command_output(["sysctl", "hw.memsize", "vm.swapusage"]),
                "page_statistics": command_output(["vm_stat"]),
            } if sys.platform == "darwin" else None,
            "docker_version": command_output([
                "docker", "version", "--format", '{{json .Server.Version}}',
            ]),
            "host_nofile_soft_hard": resource.getrlimit(resource.RLIMIT_NOFILE),
            "host_file_handles": read_optional("/proc/sys/fs/file-nr"),
            "docker_vm": command_output([
                "docker", "info", "--format", '{{json .MemTotal}} {{json .NCPU}}',
            ]),
            "container_limits": command_output([
                "docker", "inspect", self.container, "--format",
                'memory={{.HostConfig.Memory}} memory_swap={{.HostConfig.MemorySwap}} '
                'ulimits={{json .HostConfig.Ulimits}} tmpfs={{json .HostConfig.Tmpfs}}',
            ]),
            "mongodb": command_output([
                "docker", "exec", self.container, "mongosh", "--port", str(self.port), "--quiet", "--eval",
                'const s=db.serverStatus(); const p=db.adminCommand({getParameter:1,'
                'minSnapshotHistoryWindowInSeconds:1}); print(JSON.stringify({'
                'version:s.version,storage_engine:s.storageEngine.name,'
                'cache_max_bytes:Number(s.wiredTiger.cache["maximum bytes configured"]),'
                'snapshot_history_seconds:p.minSnapshotHistoryWindowInSeconds}))',
            ]),
            "container_resources": self.resources(),
        }

    def resources(self):
        # /proc/1 is mongod in the official image. These kernel counters expose
        # RSS, swap and FDs; df includes tmpfs and the Docker VM's backing disk.
        kernel = command_output([
            "docker", "exec", self.container, "sh", "-c",
            "cat /proc/meminfo; cat /proc/1/status; cat /proc/1/limits; "
            "printf 'mongod_open_fds='; ls /proc/1/fd | wc -l; df -Pk /data/db /",
        ])
        result = {"kernel": kernel}
        for field, key in (("VmRSS", "rss_bytes"), ("VmHWM", "peak_rss_bytes"),
                           ("VmSwap", "swap_bytes")):
            match = re.search(rf"^{field}:\s+(\d+)\s+kB$", kernel, re.MULTILINE)
            result[key] = int(match[1]) * 1024 if match else None
        match = re.search(r"^mongod_open_fds=\s*(\d+)$", kernel, re.MULTILINE)
        result["open_fds"] = int(match[1]) if match else None
        return result
