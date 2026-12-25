"""Started by a player's game as its --agent: hands the game's address and token for agents to the driver, in a file only this
run uses, and stays until the game ends it, or until the file is gone or another's: a case may end a game at once, and nobody would end
this then. bridge.py <file>. The game starts it anew for every session it is in."""
import json
import os
import sys
import time

to, mine = sys.argv[1], json.dumps({"url": os.environ["PE_MCP_URL"], "token": os.environ["PE_MCP_TOKEN"]})
# So that the folder can be deleted while this still runs.
os.chdir(os.path.dirname(os.path.abspath(__file__)))
with open(to + ".new", "w", encoding="utf-8") as f:
    f.write(mine)
os.replace(to + ".new", to)
while True:
    time.sleep(5)
    try:
        with open(to, encoding="utf-8") as f:
            if f.read() != mine:
                break
    except FileNotFoundError:
        break
    except OSError:
        pass  # Somebody has it open just now.
