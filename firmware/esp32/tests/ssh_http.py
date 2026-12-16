"""Проверка ESP32 в локальной сети. Нужны OpenSSH, curl, известный ключ хоста и свободный слот."""

import argparse
import ipaddress
import os
import select
import subprocess
import time


def wait_for(proc, token):
    deadline = time.monotonic() + 15
    received = bytearray()
    while token not in received:
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([proc.stdout], [], [], remaining)[0]:
            raise TimeoutError(received.decode(errors="replace"))
        chunk = os.read(proc.stdout.fileno(), 4096)
        if not chunk:
            raise RuntimeError(received.decode(errors="replace"))
        received.extend(chunk)
    print(received.decode(errors="replace").strip())


def check_http(ip, lang):
    def request(path, code, content, *args):
        cmd = ["curl", "--noproxy", "*", "-sS", "--max-time", "8", "-w", "%{http_code}",
               *args, f"http://{ip}:8080{path}"]
        result = subprocess.check_output(cmd).decode()
        if int(result[-3:]) != code or content not in result[:-3]:
            raise RuntimeError(f"{path}: HTTP {result[-3:]}, {len(result)-3} символов")

    for _ in range(10):
        request("/", 200, f'<html lang="{lang}">')
    request("/missing", 404, "404")
    request("/feedback", 200, "Спасибо, Тест" if lang == "ru" else "Thank you, Тест", "--data-urlencode", "name=Тест",
            "--data-urlencode", "msg=Проверка MultiDat")
    print("HTTP: 10 страниц, 404 и отправка формы прошли")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ip", type=ipaddress.IPv4Address)
    parser.add_argument("-i", "--identity", required=True)
    args = parser.parse_args()
    ip = str(args.ip)
    ssh = ["ssh", "-i", args.identity, "-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes",
           "-o", "StrictHostKeyChecking=yes", "-o", "ConnectTimeout=8"]
    target = "user@" + ip

    def run(command):
        return subprocess.check_output(ssh + [target, command], stdin=subprocess.DEVNULL, timeout=15)

    for _ in range(10):
        if run("whoami").strip() != b"user":
            raise RuntimeError("Ожидался пользователь user")
    print("SSH: 10 последовательных входов прошли")
    lang = run("lang").decode().strip()
    if lang not in ("en", "ru"):
        raise RuntimeError(f"Неизвестный язык {lang}")
    if b" free " not in run("slots"):
        raise RuntimeError("Нет свободного слота для httpd")
    with subprocess.Popen(ssh + ["-tt", target], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        try:
            wait_for(proc, b"$ ")
            proc.stdin.write(b"rcc httpd.c -r 8080\n")
            proc.stdin.flush()
            wait_for(proc, b":8080/")
            check_http(ip, lang)
            proc.stdin.write(b"\x03")
            proc.stdin.flush()
            wait_for(proc, b"$ ")
            proc.stdin.write(b"exit\n")
            proc.stdin.flush()
            if proc.wait(8):
                raise RuntimeError("Ошибка завершения сеанса")
        finally:
            if proc.poll() is None:
                proc.kill()
    print(run("ps").decode())


if __name__ == "__main__":
    main()
