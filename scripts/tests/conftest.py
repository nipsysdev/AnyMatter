import sys
from pathlib import Path

# The production script (imported flat by the suites below) lives one level
# up; pytest only puts this tests/ directory on sys.path itself.
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
