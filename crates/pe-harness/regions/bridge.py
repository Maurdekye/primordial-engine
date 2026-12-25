"""Started by a player's game as its --agent: hands the game's address and token for agents to the driver, in a file only this
run uses, and stays until the game ends it. bridge.py <file>. The game starts it anew for every session it is in."""
import json
import os
import sys
import time

to = sys.argv[1]
with open(to + ".new", "w", encoding="utf-8") as f:
    json.dump({"url": os.environ["PE_MCP_URL"], "token": os.environ["PE_MCP_TOKEN"]}, f)
os.replace(to + ".new", to)
while True:
    time.sleep(3600)
