Sunset 0.4.0 (crates.io, 0BSD), последняя ветка для Rust 1.90 из espup.
В runner.rs добавлен метод Runner::finish_session, чтобы отправить код
завершения, EOF и CLOSE по RFC 4254. В channel.rs входящий EOF закрывает
только вход сервера. Иначе OpenSSH с закрытым stdin теряет вывод команды.

В sshwire.rs убираются лишние старшие нули при кодировании mpint, в kex.rs
проверяется результат X25519 по RFC 8731. Тест canonical_shared_secret
покрывает нулевое значение, ведущие нули и старший знаковый бит.
