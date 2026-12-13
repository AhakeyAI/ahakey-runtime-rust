"""Select an installed macOS 26 SDK without changing the user's Xcode selection."""
import os
from pathlib import Path
import subprocess


def speech_environment():
    def version(environment):
        result = subprocess.run(['xcrun', '--sdk', 'macosx', '--show-sdk-version'], env=environment,
                                capture_output=True, text=True)
        try:
            return tuple(int(part) for part in result.stdout.strip().split('.')) if result.returncode == 0 else ()
        except ValueError:
            return ()

    environment = os.environ.copy()
    if version(environment) >= (26,):
        return environment
    candidates = []
    for app in Path('/Applications').glob('Xcode*.app'):
        candidate = {**environment, 'DEVELOPER_DIR': str(app / 'Contents/Developer')}
        sdk = version(candidate)
        if sdk >= (26,):
            candidates.append((sdk, candidate))
    if candidates:
        return max(candidates, key=lambda entry: entry[0])[1]
    raise SystemExit('SpeechAnalyzer requires an installed Xcode with macOS 26 SDK. Deployment still targets macOS 13+.')
