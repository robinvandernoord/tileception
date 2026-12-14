"""Drives the real https://web.tileception.space page in Firefox through
Marionette, presses Run tests for each address given, and prints the page's
list of results. Standard library only.

Start Firefox first with a throwaway profile, for example:

    firefox --headless --no-remote --marionette --profile "$(mktemp -d)" &

then run:

    python3 -I marionette.py 192.168.1.20 2001:db8::20
"""

import json
import socket
import sys
import time


def main(hosts):
    for _ in range(60):
        try:
            connection = socket.create_connection(("127.0.0.1", 2829))
            break
        except OSError:
            time.sleep(0.5)
    else:
        sys.exit("Marionette does not answer on port 2829")
    stream = connection.makefile("rb")
    counter = 0

    def read():
        length = b""
        while (char := stream.read(1)) != b":":
            length += char
        return json.loads(stream.read(int(length)))

    def command(name, parameters):
        nonlocal counter
        counter += 1
        data = json.dumps([0, counter, name, parameters]).encode()
        connection.sendall(str(len(data)).encode() + b":" + data)
        return read()

    read()
    command("WebDriver:NewSession", {"capabilities": {}})
    for host in hosts:
        command("WebDriver:Navigate", {"url": "https://web.tileception.space/#host=" + host})
        command(
            "WebDriver:ExecuteScript",
            {
                "script": "document.getElementById('host').value = arguments[0]; document.getElementById('run').click();",
                "args": [host],
            },
        )
        time.sleep(40)
        result = command(
            "WebDriver:ExecuteScript",
            {"script": "return document.getElementById('steps').innerText", "args": []},
        )
        print("==", host)
        print(result[3]["value"] if result[3] else result)
    command("WebDriver:DeleteSession", {})


if __name__ == "__main__":
    main(sys.argv[1:])
