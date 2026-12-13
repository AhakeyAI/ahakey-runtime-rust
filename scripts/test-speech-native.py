"""Exercise native speech behavior with fake audio, without microphone access."""
import subprocess
import sys
from pathlib import Path
from macos_speech_toolchain import speech_environment

root = Path(__file__).resolve().parents[1]
subprocess.run(['swift', 'test', '--package-path', str(root / 'native/macos'), *sys.argv[1:]],
               env=speech_environment(), check=True)
