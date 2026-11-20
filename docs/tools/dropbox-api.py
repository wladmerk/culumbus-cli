#!/usr/bin/env python3
"""Прямые вызовы API Dropbox для живой проверки (облачная сторона теста): создать/перенести/удалить файл,
посмотреть содержимое папки. Токен берёт из `~/.config/culumbus/accounts/<id>/token.json` (поле refresh_token) и ключа приложения.
Использование: dropbox-api.py <ключ приложения> <путь к token.json> mkdir|ls|put|mv|rm|me [аргументы]
Пример теста: mkdir /culumbus-dropbox-test; put /culumbus-dropbox-test/a.txt 'текст'; ls /culumbus-dropbox-test
Работать только внутри тестовой папки."""
import json, sys, urllib.request, urllib.parse, urllib.error

KEY, TOKEN_FILE, CMD = sys.argv[1], sys.argv[2], sys.argv[3]
REFRESH = json.load(open(TOKEN_FILE))["refresh_token"]

def post(url, data=None, headers=None):
    # POST без тела и без Content-Type: method="POST" (иначе urllib шлёт форму и Dropbox отвечает 400)
    r = urllib.request.Request(url, data=data, headers=headers or {}, method="POST")
    try:
        return json.load(urllib.request.urlopen(r))
    except urllib.error.HTTPError as e:
        return {"error": e.code, "body": e.read().decode()[:400]}

ACCESS = post("https://api.dropboxapi.com/oauth2/token", urllib.parse.urlencode({"grant_type": "refresh_token", "refresh_token": REFRESH, "client_id": KEY}).encode())["access_token"]
AUTH = {"Authorization": "Bearer " + ACCESS}

def rpc(ep, body=None):
    if body is None:
        return post("https://api.dropboxapi.com/2/" + ep, None, AUTH)
    return post("https://api.dropboxapi.com/2/" + ep, json.dumps(body).encode(), {**AUTH, "Content-Type": "application/json"})

def upload(path, data, mode="add"):
    return post("https://content.dropboxapi.com/2/files/upload", data, {**AUTH, "Dropbox-API-Arg": json.dumps({"path": path, "mode": mode, "autorename": False, "mute": True}), "Content-Type": "application/octet-stream"})

def ls(path):
    out, r = [], rpc("files/list_folder", {"path": path, "recursive": True})
    while True:
        out += [(e[".tag"], e["path_display"], e.get("size")) for e in r.get("entries", [])]
        if not r.get("has_more"):
            break
        r = rpc("files/list_folder/continue", {"cursor": r["cursor"]})
    return sorted(out)

a = sys.argv[4:]
if CMD == "me": print(rpc("users/get_current_account").get("email"))
elif CMD == "mkdir": print(rpc("files/create_folder_v2", {"path": a[0]}))
elif CMD == "ls": print(json.dumps(ls(a[0]), ensure_ascii=False, indent=0))
elif CMD == "put": print(upload(a[0], a[1].encode(), a[2] if len(a) > 2 else "add"))
elif CMD == "mv": print(rpc("files/move_v2", {"from_path": a[0], "to_path": a[1]}))
elif CMD == "rm": print(rpc("files/delete_v2", {"path": a[0]}))
