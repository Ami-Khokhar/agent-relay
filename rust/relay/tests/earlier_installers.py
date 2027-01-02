import hashlib
import json
import plistlib
import shlex
import sys

from helper import BINARY

SERVICE_PATH = '{home}/.local/bin:{home}/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin'
NATIVE_PLIST = '''<?xml version="1.0" encoding="UTF-8"?>
<!--
# installed by agent-relay native service installer v1
-->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array><string>{program}</string><string>serve</string></array>
<key>EnvironmentVariables</key><dict>
{environment}
</dict><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>
'''
NATIVE_UNIT = '''# installed by agent-relay native service installer v1
[Unit]
Description={description}
[Service]
ExecStart="{program}" serve
{environment}
UnsetEnvironment={unset}
Restart=on-failure
[Install]
WantedBy=default.target
'''
TOKENS = 'AGENT_RELAY_TOKEN A2A_RELAY_TOKEN A2A_RELAY_TOKEN_FILE'
WORKER_VARIABLES = 'AGENT_RELAY_WORKER_TOKEN AGENT_RELAY_TEAM_TOKEN AGENT_RELAY_PARENT_TASK_ID'
PYTHON_PLIST = '''<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{python}</string>
    <string>{script}</string>
  </array>
  <key>WorkingDirectory</key><string>{checkout}</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>{search}</string>
{environment}
  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
'''
PYTHON_UNIT = '''[Unit]
Description=agent-relay local {what} service
After=network.target

[Service]
Type=simple
WorkingDirectory={checkout}
Environment=PATH={search}
{environment}
ExecStart={python} {script}
Restart=on-failure
RestartSec=2

[Install]
WantedBy=default.target
'''
SWITCHED_MARKER = 'switched from the Python service by the agent-relay native installer v1'
SWITCHED_UNIT = '''# {marker}
[Unit]
Description=Agent Relay native service (switched)
[Service]
WorkingDirectory={checkout}
ExecStart="{program}" serve
{environment}
UnsetEnvironment={unset}
Restart=on-failure
[Install]
WantedBy=default.target
'''

OLD_SERVICE = '''import http.server, json, os, signal, socket, socketserver, subprocess, sys, urllib.error, urllib.request
http.server.HTTPServer.server_bind = socketserver.TCPServer.server_bind
config = os.path.expanduser("~/.config/agent-relay/")
with socket.socket() as probe:
    probe.bind(("127.0.0.1", 0))
    port = probe.getsockname()[1]
relay = subprocess.Popen([%r, "serve"], env={
    "AGENT_RELAY_STATE_DIR": os.path.expanduser("~/.local/state/agent-relay"), **os.environ,
    "AGENT_RELAY_PORT": str(port), "AGENT_RELAY_TOKEN_FILE": config + "token",
    "AGENT_RELAY_AGENTS_FILE": config + "agents.json"})
signal.signal(signal.SIGTERM, lambda *_: sys.exit())

class Front(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        headers = {name: self.headers[name] for name in ("Authorization", "Content-Type") if name in self.headers}
        request = urllib.request.Request("http://127.0.0.1:%%d%%s" %% (port, self.path), body or None, headers)
        try:
            answer = urllib.request.urlopen(request)
        except urllib.error.HTTPError as error:
            answer = error
        body = answer.read()
        if self.path == "/healthz":
            health = {**json.loads(body), "registry": config + "agents.json"}
            del health["schema"]
            body = json.dumps(health).encode()
        self.send_response(answer.status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    do_POST = do_GET

try:
    http.server.ThreadingHTTPServer(("127.0.0.1", int(os.environ["A2A_RELAY_PORT"])), Front).serve_forever()
finally:
    relay.terminate()
    relay.wait()
''' % str(BINARY)
OLD_ARTIFACTS = '''import http.server, os, socketserver
http.server.HTTPServer.server_bind = socketserver.TCPServer.server_bind

class Answer(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"{}")

http.server.HTTPServer(("127.0.0.1", int(os.environ["AGENT_ARTIFACTS_PORT"])), Answer).serve_forever()
'''


def definition(home, name, mac=sys.platform == 'darwin'):
    return home / (f'Library/LaunchAgents/{name}.plist' if mac else f'.config/systemd/user/{name}')


def shown(home, name, mac=sys.platform == 'darwin'):
    path = definition(home, name, mac)
    return f'\tpath = {path}\n' if mac else f'LoadState=loaded\nFragmentPath={path}\n'


def write_definition(home, name, text, mac, mode=0o600):
    path = definition(home, name, mac)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(mode)
    return name


def write_native(home, program, port, token, agents, mac=sys.platform == 'darwin'):
    state = home / '.local/state/agent-relay-native-service'
    values = {'AGENT_RELAY_HOST': '127.0.0.1', 'AGENT_RELAY_PORT': port, 'AGENT_RELAY_STATE_DIR': state,
              'XDG_STATE_HOME': state / 'xdg', 'AGENT_RELAY_AGENTS_FILE': agents, 'AGENT_RELAY_TOKEN_FILE': token}
    (state / 'xdg').mkdir(parents=True, exist_ok=True, mode=0o700)
    if mac:
        lines = [f'<key>{name}</key><string>{value}</string>' for name, value in values.items()]
        lines += ['<key>AGENT_RELAY_TOKEN</key><string></string><key>A2A_RELAY_TOKEN</key><string></string>',
                  '<key>A2A_RELAY_TOKEN_FILE</key><string></string>']
        text = NATIVE_PLIST.format(label='com.agent-relay.native', program=program, environment='\n'.join(lines))
        return write_definition(home, 'com.agent-relay.native', text, mac)
    text = NATIVE_UNIT.format(
        description='Agent Relay native service', program=program,
        environment='\n'.join(f'Environment="{name}={value}"' for name, value in values.items()),
        unset=f'{TOKENS} {WORKER_VARIABLES}')
    return write_definition(home, 'agent-relay-native.service', text, mac)


def write_native_artifacts(home, program, port, content_port, mac=sys.platform == 'darwin'):
    values = {'AGENT_ARTIFACTS_HOST': '127.0.0.1', 'AGENT_ARTIFACTS_PORT': port,
              'AGENT_ARTIFACTS_CONTENT_PORT': content_port}
    if mac:
        lines = [f'<key>{name}</key><string>{value}</string>' for name, value in values.items()]
        lines.append('<key>AGENT_ARTIFACTS_ALLOW_REMOTE</key><string></string>')
        name = 'com.agent-relay.native.artifacts'
        return write_definition(home, name, NATIVE_PLIST.format(label=name, program=program,
                                                                environment='\n'.join(lines)), mac)
    text = NATIVE_UNIT.format(description='Agent Relay native artifact service', program=program,
                              environment='\n'.join(f'Environment="{name}={value}"' for name, value in values.items()),
                              unset='AGENT_ARTIFACTS_ALLOW_REMOTE')
    return write_definition(home, 'agent-relay-native-artifacts.service', text, mac)


def write_python(home, port, artifacts_port=None, mac=sys.platform == 'darwin'):
    search = SERVICE_PATH.format(home=home)
    (source := home.parent / 'checkout/src').mkdir(parents=True)
    (source / 'server.py').write_text(OLD_SERVICE)
    (source / 'artifact_server.py').write_text(OLD_ARTIFACTS)
    state = home / '.local/state/agent-relay'
    state.mkdir(parents=True, exist_ok=True)
    jobs = [('com.agent-relay', 'agent-relay.service', 'task', 'server.py', 'relay.log', {'A2A_RELAY_PORT': port})]
    if artifacts_port:
        jobs.append(('com.agent-relay.artifacts', 'agent-relay-artifacts.service', 'artifact', 'artifact_server.py',
                     'artifacts.log', {'AGENT_ARTIFACTS_PORT': artifacts_port,
                                       'AGENT_ARTIFACTS_CONTENT_PORT': artifacts_port + 1}))
    names = []
    for label, unit, what, script, log, values in jobs:
        common = dict(python=sys.executable, script=source / script, checkout=source.parent, search=search)
        if mac:
            lines = [f'    <key>{name}</key><string>{value}</string>' for name, value in values.items()]
            text = PYTHON_PLIST.format(label=label, log=state / log, environment='\n'.join(lines), **common)
        else:
            lines = [f'Environment={name}={value}' for name, value in values.items()]
            text = PYTHON_UNIT.format(what=what, environment='\n'.join(lines), **common)
        names.append(write_definition(home, label if mac else unit, text, mac, 0o644))
    timer = 'com.agent-relay.update' if mac else 'agent-relay-update.timer'
    names.append(write_definition(home, timer, 'release check\n', mac, 0o644))
    command = home / '.local/bin/agent-relay'
    command.parent.mkdir(parents=True, exist_ok=True)
    command.write_text('#!/bin/sh\n# installed by agent-relay scripts/install-service.sh\n'
                       f'exec env AGENT_RELAY_PORT={port} {shlex.quote(sys.executable)} {shlex.quote(str(source / "cli.py"))} "$@"\n')
    command.chmod(0o755)
    return names


def write_switched(home, program, port, mac=sys.platform == 'darwin'):
    checkout, state, config = home.parent / 'checkout', home / '.local/state/agent-relay', home / '.config/agent-relay'
    search, registry = SERVICE_PATH.format(home=home), str(config / 'agents.json')
    values = {'AGENT_RELAY_HOST': '127.0.0.1', 'AGENT_RELAY_PORT': str(port), 'AGENT_RELAY_STATE_DIR': str(state),
              'XDG_STATE_HOME': str(home / '.local/state'), 'AGENT_RELAY_AGENTS_FILE': registry,
              'AGENT_RELAY_TOKEN_FILE': str(config / 'token'), 'PATH': search}
    name = 'com.agent-relay.native.switched' if mac else 'agent-relay-native-switched.service'
    if mac:
        text = plistlib.dumps({'Label': name, 'ProgramArguments': [str(program), 'serve'],
                               'WorkingDirectory': str(checkout), 'EnvironmentVariables': values, 'RunAtLoad': True,
                               'KeepAlive': {'SuccessfulExit': False}}).decode()
        text = text.replace('?>\n', f'?>\n<!-- {SWITCHED_MARKER} -->\n', 1)
    else:
        text = SWITCHED_UNIT.format(
            marker=SWITCHED_MARKER, checkout=checkout, program=program, unset=f'{TOKENS} {WORKER_VARIABLES}',
            environment='\n'.join(f'Environment="{key}={value}"' for key, value in values.items()))
    state.chmod(0o700)
    (record := home / '.local/state/agent-relay-switch').mkdir(mode=0o700)
    (record / 'record.json').touch(mode=0o600)
    (record / 'record.json').write_text(json.dumps({
        'port': port, 'timer_was_on': True, 'timer_disabled': True, 'cli': None, 'done': True,
        'native': {'binary': str(program), 'checkout': str(checkout), 'search': search, 'registry': registry,
                   'sha256': hashlib.sha256(text.encode()).hexdigest()}}))
    command = ' '.join(f'{key}={shlex.quote(value)}' for key, value in values.items())
    (home / '.local/bin/agent-relay').write_text(
        f'#!/bin/sh\n# switched by agent-relay native installer\nexec env {command} {shlex.quote(str(program))} "$@"\n')
    return write_definition(home, name, text, mac)
