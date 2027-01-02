/*
 * SPDX-FileCopyrightText: 2026 Sven Shi
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

import { zhCNPluginDefined } from "../zh-CN/plugin-defined";
import type { LocaleResourceShape } from "../../types";

export const ruRUPluginDefined = {
  pluginTypes: {
    labels: {
      server: "Сервер",
      executor: "Исполнитель",
      matcher: "Матчер",
      provider: "Провайдер",
    },
    descriptions: {
      server: "Служба прослушивания",
      executor: "Обработчик запросов",
      matcher: "Матчер",
      provider: "Источник данных",
    },
    statuses: {
      running: "Работает",
      stopped: "Остановлен",
      error: "Ошибка",
    },
  },
  kinds: {
    udp_server: {
      name: "UDP-сервер",
      description:
        "Стандартная точка входа DNS по UDP, передающая запрос указанному исполнителю",
      fields: {
        entry: {
          label: "Входной исполнитель",
          description:
            "Укажите входной исполнитель, обрабатывающий все запросы этого сервера (прослушивателя) — обычно это плагин sequence.",
        },
        listen: {
          label: "Адрес прослушивания",
          description: "Укажите UDP-адрес прослушивания.",
          example: "0.0.0.0:53",
        },
        workers: {
          label: "Число обработчиков",
          description:
            "Число параллельных циклов приёма UDP через SO_REUSEPORT. По умолчанию на Linux используется от 1 до 8 обработчиков в зависимости от числа доступных процессоров, на других платформах и для порта :0 — один.",
          example: "4",
        },
        socket_buffer_size: {
          label: "Размер буфера сокета",
          description:
            "Размер буферов приёма и отправки каждого сокета. По умолчанию 128 КиБ, максимум 4 МиБ.",
          example: "256kb",
        },
      },
      metrics: {
        labels: {
          server_request_total: "Всего запросов",
          server_completed_total: "Завершено",
          server_controlled_total: "Досрочно остановлено",
          server_failed_total: "Ошибки (SERVFAIL)",
          server_inflight: "В обработке",
          server_latency_count: "Замеры задержки",
          server_latency_sum_ms: "Суммарная задержка (мс)",
        },
        help: {
          server_request_total:
            "Общее число входящих DNS-запросов, принятых и обработанных сервером.",
          server_completed_total:
            "Общее число запросов, которые цепочка исполнителей завершила штатно.",
          server_controlled_total:
            "Общее число запросов, завершившихся досрочно из-за активной остановки исполнителем (stop/return).",
          server_failed_total:
            "Общее число запросов, на которые возвращён ответ SERVFAIL из-за сбоя входного исполнителя.",
          server_inflight:
            "Число запросов, которые сервер обрабатывает в данный момент.",
          server_latency_count:
            "Число завершённых запросов, учтённых в статистике задержки сервера.",
          server_latency_sum_ms:
            "Суммарная задержка обработки (в миллисекундах) всех завершённых запросов.",
        },
        derived: {
          "latency:server": "Средняя задержка",
          "percent:server_failed_total/server_request_total": "Доля ошибок",
        },
      },
    },
    tcp_server: {
      name: "TCP / DoT-сервер",
      description:
        "DNS поверх TCP; после настройки сертификата работает как точка входа DoT",
      fields: {
        entry: {
          label: "Входной исполнитель",
          description:
            "Указывает входной исполнитель, используемый, когда TCP- или DoT-запросы попадают в цепочку политик.",
        },
        listen: {
          label: "Адрес прослушивания",
          description: "Укажите TCP-адрес прослушивания.",
          example: ":53",
        },
        cert: {
          label: "TLS-сертификат",
          description: "Укажите путь к файлу TLS-сертификата.",
          example: "/etc/oxidns/server.crt",
        },
        key: {
          label: "Приватный TLS-ключ",
          description: "Укажите путь к файлу приватного TLS-ключа.",
          example: "/etc/oxidns/server.key",
        },
        idle_timeout: {
          label: "Тайм-аут простоя (с)",
          description: "Укажите тайм-аут простоя соединения.",
        },
      },
      metrics: {
        labels: {
          server_request_total: "Всего запросов",
          server_completed_total: "Завершено",
          server_controlled_total: "Досрочно остановлено",
          server_failed_total: "Ошибки (SERVFAIL)",
          server_inflight: "В обработке",
          server_latency_count: "Замеры задержки",
          server_latency_sum_ms: "Суммарная задержка (мс)",
        },
        help: {
          server_request_total:
            "Общее число входящих DNS-запросов, принятых и обработанных сервером.",
          server_completed_total:
            "Общее число запросов, которые цепочка исполнителей завершила штатно.",
          server_controlled_total:
            "Общее число запросов, завершившихся досрочно из-за активной остановки исполнителем (stop/return).",
          server_failed_total:
            "Общее число запросов, на которые возвращён ответ SERVFAIL из-за сбоя входного исполнителя.",
          server_inflight:
            "Число запросов, которые сервер обрабатывает в данный момент.",
          server_latency_count:
            "Число завершённых запросов, учтённых в статистике задержки сервера.",
          server_latency_sum_ms:
            "Суммарная задержка обработки (в миллисекундах) всех завершённых запросов.",
        },
        derived: {
          "latency:server": "Средняя задержка",
          "percent:server_failed_total/server_request_total": "Доля ошибок",
        },
      },
    },
    http_server: {
      name: "HTTP / DoH-сервер",
      description:
        "DNS поверх HTTPS; поддерживает сопоставление нескольких путей с исполнителями",
      fields: {
        entries: {
          label: "Сопоставление путей",
          description: "Задайте сопоставление HTTP-путей с исполнителями.",
          example: '[{"path":"/dns-query","exec":"seq_main"}]',
        },
        "entries[]": {
          label: "Сопоставление путей",
        },
        "entries[].path": {
          label: "Путь",
          description: "Укажите путь запроса DoH.",
          example: "/dns-query",
        },
        "entries[].exec": {
          label: "Исполнитель",
          description:
            "Указывает исполнитель, обрабатывающий запросы по этому пути.",
          example: "seq_main",
        },
        "entries[].json_api": {
          label: "JSON DNS API",
          description:
            "При включении GET-запросы по этому пути могут использовать параметры JSON DNS API; RFC 8484 GET/POST остаётся доступным всегда.",
        },
        listen: {
          label: "Адрес прослушивания",
          description: "Укажите HTTP/HTTPS-адрес прослушивания.",
          example: ":443",
        },
        src_ip_header: {
          label: "Заголовок исходного IP",
          description:
            "Указывает имя поля, из которого берётся реальный исходный адрес клиента в заголовке запроса.",
          example: "X-Forwarded-For",
        },
        cert: {
          label: "HTTPS-сертификат",
          description: "Укажите путь к файлу HTTPS-сертификата.",
          example: "/etc/oxidns/server.crt",
        },
        key: {
          label: "Приватный HTTPS-ключ",
          description: "Укажите путь к файлу приватного HTTPS-ключа.",
          example: "/etc/oxidns/server.key",
        },
        idle_timeout: {
          label: "Тайм-аут простоя (с)",
          description: "Указывает тайм-аут простоя HTTP-соединения.",
        },
        enable_http3: {
          label: "Включить HTTP/3",
          description: "Определяет, включается ли также HTTP/3.",
        },
      },
      metrics: {
        labels: {
          server_request_total: "Всего запросов",
          server_completed_total: "Завершено",
          server_controlled_total: "Досрочно остановлено",
          server_failed_total: "Ошибки (SERVFAIL)",
          server_inflight: "В обработке",
          server_latency_count: "Замеры задержки",
          server_latency_sum_ms: "Суммарная задержка (мс)",
        },
        help: {
          server_request_total:
            "Общее число входящих DNS-запросов, принятых и обработанных сервером.",
          server_completed_total:
            "Общее число запросов, которые цепочка исполнителей завершила штатно.",
          server_controlled_total:
            "Общее число запросов, завершившихся досрочно из-за активной остановки исполнителем (stop/return).",
          server_failed_total:
            "Общее число запросов, на которые возвращён ответ SERVFAIL из-за сбоя входного исполнителя.",
          server_inflight:
            "Число запросов, которые сервер обрабатывает в данный момент.",
          server_latency_count:
            "Число завершённых запросов, учтённых в статистике задержки сервера.",
          server_latency_sum_ms:
            "Суммарная задержка обработки (в миллисекундах) всех завершённых запросов.",
        },
        derived: {
          "latency:server": "Средняя задержка",
          "percent:server_failed_total/server_request_total": "Доля ошибок",
        },
      },
    },
    quic_server: {
      name: "QUIC / DoQ-сервер",
      description: "DNS поверх QUIC; служит точкой входа DoQ",
      fields: {
        entry: {
          label: "Входной исполнитель",
          description:
            "Указывает входной исполнитель, используемый, когда DoQ-запросы попадают в цепочку политик.",
        },
        listen: {
          label: "Адрес прослушивания",
          description: "Укажите QUIC-адрес прослушивания.",
          example: ":853",
        },
        cert: {
          label: "TLS-сертификат",
          description: "Укажите файл TLS-сертификата, необходимый для DoQ.",
          example: "/etc/oxidns/server.crt",
        },
        key: {
          label: "Приватный TLS-ключ",
          description:
            "Укажите файл приватного TLS-ключа, необходимый для DoQ.",
          example: "/etc/oxidns/server.key",
        },
        idle_timeout: {
          label: "Тайм-аут простоя (с)",
          description: "Указывает тайм-аут простоя транспорта QUIC.",
        },
      },
      metrics: {
        labels: {
          server_request_total: "Всего запросов",
          server_completed_total: "Завершено",
          server_controlled_total: "Досрочно остановлено",
          server_failed_total: "Ошибки (SERVFAIL)",
          server_inflight: "В обработке",
          server_latency_count: "Замеры задержки",
          server_latency_sum_ms: "Суммарная задержка (мс)",
        },
        help: {
          server_request_total:
            "Общее число входящих DNS-запросов, принятых и обработанных сервером.",
          server_completed_total:
            "Общее число запросов, которые цепочка исполнителей завершила штатно.",
          server_controlled_total:
            "Общее число запросов, завершившихся досрочно из-за активной остановки исполнителем (stop/return).",
          server_failed_total:
            "Общее число запросов, на которые возвращён ответ SERVFAIL из-за сбоя входного исполнителя.",
          server_inflight:
            "Число запросов, которые сервер обрабатывает в данный момент.",
          server_latency_count:
            "Число завершённых запросов, учтённых в статистике задержки сервера.",
          server_latency_sum_ms:
            "Суммарная задержка обработки (в миллисекундах) всех завершённых запросов.",
        },
        derived: {
          "latency:server": "Средняя задержка",
          "percent:server_failed_total/server_request_total": "Доля ошибок",
        },
      },
    },
    sequence: {
      name: "Последовательность",
      description:
        "Выстраивает матчеры и исполнители в заданном порядке; самый распространённый входной исполнитель",
      fields: {
        args: {
          label: "Цепочка правил",
          description: "Задайте цепочку правил для sequence.",
          example: "$cache_main\nmatches: !$has_resp, exec: $forward_main",
        },
        "args[]": {
          label: "Правило",
        },
        "args[].matches": {
          label: "Условие сопоставления",
          description: "Задайте условия сопоставления для текущего правила.",
          example: "$has_resp\nqname domain:example.com\n!$blocked",
        },
        "args[].matches.$matcher_ref": {
          label: "Ссылка на матчер",
          example: "has_resp",
        },
        "args[].matches.$input": {
          label: "Введите значение",
          example: "qname domain:example.com",
        },
        "args[].exec": {
          label: "Выполнить действие",
          description:
            "Задаёт действие, выполняемое при срабатывании правила. Можно указать исполнитель или встроенное действие: accept, return, reject, jump, goto, mark, set_mark. mark добавляет значения, а set_mark заменяет весь набор меток; reject принимает имена RCODE без учёта регистра и числовые значения.",
          example:
            "$forward_main / accept / reject SERVFAIL / mark 1,2 / set_mark 2,3 / jump seq_tag",
        },
      },
    },
    edns_filter: {
      name: "Фильтр EDNS",
      description:
        "Фильтрует EDNS-опции запроса в оставшейся цепочке; при выходе может опционально восстанавливать запрос целиком.",
      fields: {
        policy: {
          label: "Базовая политика",
          description:
            "Сохранить все, удалить все или оставить только коды опций, зарегистрированные IANA.",
          options: {
            preserve: "Сохранить все",
            strip: "Удалить все",
            strip_unknown: "Только зарегистрированные",
          },
        },
        allowlist: {
          label: "Разрешённые коды опций",
          description:
            "Массив целых чисел (0–65535). Пустой массив не накладывает ограничений; иначе сохраняются только перечисленные коды, прошедшие базовую политику.",
        },
        denylist: {
          label: "Запрещённые коды опций",
          description:
            "Массив целых чисел (0–65535); применяется последним и имеет приоритет над списком разрешённых.",
        },
        restore_request: {
          label: "Восстанавливать запрос при выходе",
          description:
            "По умолчанию при выходе восстанавливается весь входящий запрос, включая изменения последующих исполнителей. Отключите, чтобы сохранить изменения. Ответ и прочее состояние контекста не откатываются.",
        },
      },
    },
    forward: {
      name: "Forward",
      description:
        "Отправляет запрос одному или нескольким upstream DNS-серверам",
      fields: {
        concurrent: {
          label: "Число одновременных upstream",
          description:
            "Задаёт число параллельных запросов в режиме нескольких upstream.",
        },
        response_selection: {
          label: "Выбор ответа",
          description:
            "Задаёт способ выбора результата, когда одновременные ответы upstream расходятся.",
          options: {
            fastest: "Самый быстрый ответ",
            balanced: "Сбалансированный",
            prefer_positive: "Предпочтение положительному ответу",
            consensus: "Консенсус по отрицательным",
          },
        },
        bogus_answer_ips: {
          label: "Недопустимые адреса в ответах",
          description:
            "Укажите IP-адреса, сети CIDR или файлы правил. Если запись A или AAAA в секции ответов совпадает с правилом, весь ответ отбрасывается.",
          example: "0.0.0.0/8",
        },
        "bogus_answer_ips[]": {
          label: "Введите значение",
          example: "0.0.0.0",
        },
        upstreams: {
          label: "Список upstream",
          description: "Задайте одну или несколько целей upstream.",
          example: "udp://1.1.1.1:53",
        },
        "upstreams[].tag": {
          label: "Идентификатор upstream",
          description:
            "Служит для идентификации отдельного upstream в журнале, чтобы упростить диагностику при конкуренции нескольких upstream.",
          example: "cf_udp",
        },
        "upstreams[].addr": {
          label: "Адрес upstream",
          description: "Задайте адрес upstream, тип протокола и целевой узел.",
          example: "udp://1.1.1.1:53",
        },
        "upstreams[].outbound": {
          label: "Профиль исходящих подключений",
          description:
            "Укажите профиль из network.outbound.profiles, чтобы подставить в этот upstream резолвер и прокси по умолчанию. Локальные dial_addr, bootstrap и socks5 имеют приоритет.",
          example: "profile-1",
        },
        "upstreams[].dial_addr": {
          label: "IP для подключения",
          description:
            "Указывает фактический IP для подключения; имя узла из addr сохраняется для SNI, Host и проверки сертификата. При одновременной настройке с bootstrap это поле имеет приоритет.",
          example: "203.0.113.53",
        },
        "upstreams[].port": {
          label: "Переопределение порта",
          description: "Переопределяет порт протокола по умолчанию.",
          example: "443",
        },
        "upstreams[].bootstrap": {
          label: "Bootstrap",
          description:
            "Задаёт bootstrap-резолвер для upstream с доменными именами. Должен быть в виде IP:port; если опущен, при первом подключении используется системное разрешение имён; игнорируется, если также задан dial_addr.",
          example: "8.8.8.8:53",
        },
        "upstreams[].bootstrap_version": {
          label: "Версия IP для bootstrap",
          description:
            "Определяет предпочтительный протокол для bootstrap: IPv4 или IPv6.",
          options: {
            "4": "IPv4",
            "6": "IPv6",
          },
        },
        "upstreams[].socks5": {
          label: "SOCKS5-прокси",
          description: "Укажите SOCKS5-прокси для соединений с upstream.",
          example: "user:pass@127.0.0.1:1080",
        },
        "upstreams[].idle_timeout": {
          label: "Тайм-аут простоя соединения (с)",
          description:
            "Задайте время удержания простаивающих соединений в пуле.",
          example: "30",
        },
        "upstreams[].max_conns": {
          label: "Максимальное число соединений",
          description:
            "Задайте верхний предел числа соединений в пуле, в диапазоне 1..4096.",
          example: "256",
        },
        "upstreams[].min_conns": {
          label: "Минимальное число соединений",
          description:
            "Задайте минимальное число заранее прогретых соединений, удерживаемых пулом. По умолчанию 0, диапазон 0..4096; не должно превышать max_conns.",
        },
        "upstreams[].insecure_skip_verify": {
          label: "Пропустить проверку TLS",
          description: "Определяет, пропускается ли проверка TLS-сертификата.",
        },
        "upstreams[].timeout": {
          label: "Тайм-аут запроса",
          description: "Задайте тайм-аут запроса к отдельному upstream.",
          example: "3s",
        },
        "upstreams[].enable_pipeline": {
          label: "Включить конвейерную обработку",
          description: "Включает конвейерную обработку для TCP или DoT.",
        },
        "upstreams[].enable_http3": {
          label: "Включить HTTP/3",
          description: "Определяет, использует ли DoH протокол HTTP/3.",
        },
        "upstreams[].so_mark": {
          label: "SO_MARK",
          description: "Задаёт параметр Linux SO_MARK.",
          example: "100",
        },
        "upstreams[].bind_to_device": {
          label: "Привязать к сетевому интерфейсу",
          description: "Задаёт параметр Linux SO_BINDTODEVICE.",
          example: "eth0",
        },
        short_circuit: {
          label: "Останавливать дальнейшее выполнение при успехе",
          description:
            "Определяет, следует ли сразу останавливать последующую цепочку исполнителей после получения успешного ответа upstream.",
        },
      },
      quickSetup: {
        paramPlaceholder: "1.1.1.1 short_circuit=true",
      },
      metrics: {
        labels: {
          forward_query_total: "Запросы Forward",
          forward_success_total: "Успешные запросы Forward",
          forward_error_total: "Ошибки Forward",
          forward_timeout_total: "Тайм-ауты Forward",
          forward_incomplete_alias_selected_total: "Неполные ответы с CNAME",
          forward_bogus_answer_total: "Отброшенные ответы",
          forward_latency_count: "Замеры задержки",
          forward_latency_sum_ms: "Суммарная задержка (мс)",
          forward_upstream_query_total: "Запросы upstream",
          forward_upstream_success_total: "Успешные запросы upstream",
          forward_upstream_error_total: "Ошибки upstream",
          forward_upstream_timeout_total: "Тайм-ауты upstream",
          forward_upstream_bogus_total: "Отброшенные ответы апстрима",
          forward_upstream_adopted_total: "Выбранные ответы апстрима",
          forward_upstream_latency_count: "Замеры задержки upstream",
          forward_upstream_latency_sum_ms: "Суммарная задержка upstream (мс)",
        },
        help: {
          forward_query_total:
            "Общее число запросов, инициированных исполнителем forward.",
          forward_success_total:
            "Число запросов forward, для которых источник ответа выбран плагином forward; последующие исполнители всё ещё могут изменить или заменить ответ.",
          forward_error_total:
            "Число запросов forward, для которых не удалось выбрать DNS-ответ.",
          forward_timeout_total:
            "Общее число запросов, не получивших ответа от upstream из-за тайм-аута.",
          forward_incomplete_alias_selected_total:
            "Сколько раз режим balanced, prefer_positive или consensus выбрал неполный ответ с CNAME как лучший из доступных.",
          forward_bogus_answer_total:
            "Число ответов, отброшенных из-за совпадения адреса с bogus_answer_ips.",
          forward_latency_count:
            "Число завершённых запросов, учтённых в статистике задержки.",
          forward_latency_sum_ms:
            "Суммарная задержка в миллисекундах для всех завершённых переадресованных запросов.",
          forward_upstream_query_total:
            "Общее число запросов, отправленных этому upstream.",
          forward_upstream_success_total:
            "Число DNS-ответов, полученных от этого upstream, включая отброшенные плагином forward.",
          forward_upstream_error_total:
            "Число сбоев запросов к этому upstream.",
          forward_upstream_timeout_total:
            "Число тайм-аутов запросов к этому upstream.",
          forward_upstream_bogus_total:
            "Число ответов этого апстрима, отброшенных из-за совпадения адреса с bogus_answer_ips.",
          forward_upstream_adopted_total:
            "Сколько раз forward выбрал ответ этого апстрима. Последующие исполнители могут изменить или заменить ответ.",
          forward_upstream_latency_count:
            "Число запросов, учтённых в статистике задержки этого upstream.",
          forward_upstream_latency_sum_ms:
            "Суммарная задержка (в миллисекундах) всех запросов к этому upstream.",
        },
        derived: {
          "percent:forward_success_total/forward_query_total": "Доля успешных",
          "latency:forward": "Средняя задержка",
        },
      },
    },
    cache: {
      name: "Кэш",
      description:
        "Кэш с учётом TTL, отрицательным кэшированием, ленивым кэшем и сохранением на диск",
      fields: {
        size: {
          label: "Максимум записей",
          description: "Задаёт максимальное число записей в кэше.",
        },
        lazy_cache_ttl: {
          label: "TTL ленивого кэша (с)",
          description:
            "Включает ленивый кэш для успешных положительных ответов.",
        },
        stale_response_ttl: {
          label: "TTL устаревшего ответа (с)",
          description:
            "Задаёт TTL, записываемый в устаревшие ответы; действует только вместе с lazy_cache_ttl.",
        },
        dump_file: {
          label: "Файл сохранения",
          description: "Укажите путь к файлу сохранения кэша.",
          example: "./dns_cache.dump",
        },
        dump_interval: {
          label: "Интервал сохранения (с)",
          description: "Задаёт, как часто кэш сбрасывается на диск.",
        },
        short_circuit: {
          label: "Останавливать дальнейшее выполнение при попадании",
          description:
            "Определяет, прекращать ли сразу дальнейшее выполнение после попадания в кэш.",
        },
        cache_negative: {
          label: "Кэшировать отрицательные ответы",
          description: "Определяет, кэшируются ли NXDOMAIN и NODATA.",
        },
        max_negative_ttl: {
          label: "Верхний предел TTL отрицательного кэша",
          description: "Задаёт предел TTL для отрицательного кэша.",
        },
        negative_ttl_without_soa: {
          label: "TTL отрицательного кэша без SOA",
          description:
            "Задаёт резервный TTL для отрицательных ответов без SOA.",
        },
        max_positive_ttl: {
          label: "Верхний предел TTL положительных ответов",
          description: "Задаёт верхний предел TTL для положительных ответов.",
        },
        min_positive_ttl: {
          label: "Минимальный TTL положительного кэша",
          description:
            "Задаёт минимальный TTL положительного ответа, необходимый для попадания в кэш.",
        },
        ecs_in_key: {
          label: "Включать ECS в ключ кэша",
          description:
            "Определяет, учитывается ли область ECS при вычислении ключа кэша.",
        },
      },
      quickSetup: {
        paramPlaceholder: "short_circuit=true",
      },
      metrics: {
        labels: {
          cache_lookup_total: "Обращения к кэшу",
          cache_hit_total: "Попадания",
          cache_miss_total: "Промахи",
          cache_expired_total: "Истёкшие",
          cache_insert_total: "Записано в кэш",
          cache_skip_total: "Пропущено",
          cache_lazy_refresh_total: "Ленивое обновление",
          cache_entry_count: "Записи",
        },
        help: {
          cache_lookup_total:
            "Общее число обращений к кэшу для запросов с пригодными для кэширования ключами.",
          cache_hit_total:
            "Общее число попаданий в кэш с классификацией по свежести (fresh = прямые попадания, stale = доступна устаревшая запись).",
          cache_miss_total: "Общее число промахов кэша.",
          cache_expired_total:
            "Число случаев, когда при поиске были найдены и удалены истёкшие записи.",
          cache_insert_total:
            "Общее число вставок или обновлений записей кэша.",
          cache_skip_total:
            "Общее число ответов, не записанных в кэш из-за политики записи (усечённые ответы, отсутствие TTL, неполные ответы с псевдонимами, малый положительный TTL).",
          cache_lazy_refresh_total:
            "Общее число попыток фонового обновления ленивого кэша (по результату: started / success / failed).",
          cache_entry_count:
            "Число записей, находящихся в кэше в данный момент.",
        },
        derived: {
          "percent:cache_hit_total/cache_lookup_total": "Доля попаданий",
        },
      },
    },
    load_balance: {
      name: "Балансировка нагрузки",
      description:
        "Распределяет запросы между ветками исполнителей по кругу, случайно или с учётом весов",
      fields: {
        strategy: {
          label: "Стратегия выбора",
          description:
            "За один вызов выполняется одна ветка. Круговой обход начинается с первого элемента и сбрасывается при перезагрузке.",
          options: {
            round_robin: "Круговая",
            random: "Случайная",
            weighted_random: "Случайная с весами",
          },
        },
        executors: {
          label: "Исполнители-кандидаты",
          description:
            "Непустой список различных исполнителей. Промежуточные обработчики размещайте внутри полной целевой последовательности.",
        },
        "executors[]": {
          label: "Ветка",
        },
        "executors[].exec": {
          label: "Исполнитель",
          description:
            "Обычный тег исполнителя без $. Выражения быстрой настройки не поддерживаются.",
        },
        "executors[].weight": {
          label: "Вес",
          description:
            "Положительное целое число, по умолчанию 1. Используется только при случайном выборе с весами.",
        },
      },
      metrics: {
        labels: {
          load_balance_selected_total: "Выборы веток",
          load_balance_error_total: "Ошибки веток",
        },
        help: {
          load_balance_selected_total:
            "Число выборов по каждому исполнителю, включая впоследствии отменённые вызовы.",
          load_balance_error_total:
            "Вызовы выбранной ветки, вернувшие ошибку выполнения. Обычный возврат без ответа ошибкой не считается.",
        },
      },
    },
    fallback: {
      name: "Fallback",
      description:
        "Переключается на резервный исполнитель, если основной путь даёт сбой или работает слишком медленно",
      fields: {
        primary: {
          label: "Основной исполнитель",
          description: "Укажите основной исполнитель.",
        },
        secondary: {
          label: "Резервный исполнитель",
          description: "Укажите резервный исполнитель.",
        },
        threshold: {
          label: "Порог переключения (мс)",
          description:
            "Задаёт задержку резервного пути; 0 допускает немедленное выполнение и перехват.",
        },
        always_standby: {
          label: "Держать резервный путь наготове параллельно",
          description:
            "Определяет, находится ли резервный путь в режиме ожидания одновременно с основным.",
        },
        short_circuit: {
          label: "Останавливать дальнейшее выполнение при успехе",
          description:
            "Определяет, останавливать ли сразу последующие цепочки исполнителей после того, как основной или резервный путь выбрал итоговый ответ.",
        },
      },
      metrics: {
        labels: {
          fallback_primary_total: "Основная цепочка",
          fallback_primary_error_total: "Сбои основной цепочки",
          fallback_secondary_total: "Переходы на резерв",
        },
        help: {
          fallback_primary_total: "Общее число вызовов основного исполнителя.",
          fallback_primary_error_total:
            "Общее число случаев, когда основной исполнитель не дал ответа.",
          fallback_secondary_total:
            "Общее число вызовов резервного исполнителя.",
        },
        derived: {
          "percent:fallback_secondary_total/fallback_primary_total":
            "Доля переходов на резерв",
        },
      },
    },
    hosts: {
      name: "Hosts",
      description:
        "Напрямую возвращает статические A/AAAA по правилам доменных имён",
      fields: {
        format: {
          label: "Формат правил",
          description:
            "Выберите формат правил для entries и files; если опущен, используется oxidns.",
          options: {
            oxidns: "OxiDNS (сначала домен)",
            standard: "Стандартный hosts (сначала IP)",
          },
        },
        entries: {
          label: "Правила hosts в конфигурации",
          description:
            "Синтаксис выбирается полем format; в standard используется «IP имя_узла [псевдонимы…]».",
          example:
            "router.local 192.168.1.1\nfull:gateway.local 192.168.1.2\ndomain:svc.local 10.0.0.10\nkeyword:nas 192.168.1.20\nregexp:^api[0-9]+\\.corp\\.local$ 10.10.0.5",
        },
        "entries[]": {
          label: "Введите значение",
          example: "router.local 192.168.1.1",
        },
        files: {
          label: "Файл hosts",
          description:
            "Загружает внешние файлы правил hosts в выбранном формате.",
          example: "/etc/oxidns/hosts.txt",
        },
        "files[]": {
          label: "Введите значение",
          example: "/etc/oxidns/hosts.txt",
        },
        short_circuit: {
          label: "Останавливать дальнейшее выполнение при попадании",
          description:
            "Определяет, останавливать ли сразу последующую цепочку исполнителей после срабатывания и формирования локального ответа.",
        },
      },
      metrics: {
        labels: {
          hosts_hit_total: "Попадания",
          hosts_miss_total: "Промахи",
        },
        help: {
          hosts_hit_total:
            "Общее число срабатываний правила hosts с формированием локального ответа.",
          hosts_miss_total:
            "Общее число запросов, не совпавших ни с одним правилом hosts.",
        },
        derived: {
          "percent_of_sum:hosts_hit_total/hosts_hit_total+hosts_miss_total":
            "Доля попаданий",
        },
      },
    },
    arbitrary: {
      name: "Произвольные записи",
      description:
        "Загружает статические DNS-записи и формирует ответы при совпадении",
      fields: {
        rules: {
          label: "Статические записи",
          description:
            "Задайте список статических записей прямо в конфигурации.",
          example:
            'example.com. 60 IN TXT "hello world"\nwww.example.com. 120 IN A 192.0.2.10',
        },
        "rules[]": {
          label: "Введите значение",
          example: 'example.com. 60 IN TXT "hello world"',
        },
        files: {
          label: "Файл записей",
          description: "Укажите список файлов статических записей.",
          example: "/etc/oxidns/zone.txt",
        },
        "files[]": {
          label: "Введите значение",
          example: "/etc/oxidns/zone.txt",
        },
        short_circuit: {
          label: "Останавливать дальнейшее выполнение при срабатывании",
          description:
            "Определяет, следует ли сразу останавливать последующие цепочки исполнителей после срабатывания и формирования локального ответа.",
        },
      },
    },
    response: {
      name: "Ответ",
      description:
        "Формирует и подменяет полный DNS-ответ с явными секциями записей",
      fields: {
        rcode: {
          label: "Код ответа",
          description:
            "Базовый DNS RCODE в виде десятичного числа или мнемоники без учёта регистра.",
          example: "NOERROR / NXDOMAIN / 3",
        },
        authoritative: {
          label: "Авторитетный ответ (AA)",
          description: "Устанавливает флаг DNS Authoritative Answer.",
        },
        authentic_data: {
          label: "Достоверные данные (AD)",
          description: "Устанавливает флаг DNS Authentic Data.",
        },
        answers: {
          label: "Записи ответа",
          description:
            "Одна ресурсная запись (RR) в формате файла зоны на элемент; {qname} и {qclass} относятся к имени и классу первого запроса.",
          example: "{qname} 300 {qclass} A 192.0.2.10",
        },
        "answers[]": {
          label: "Введите значение",
          example: "{qname} 300 {qclass} A 192.0.2.10",
        },
        authorities: {
          label: "Авторитетные записи (Authority)",
          description:
            "Одна RR в формате файла зоны на элемент; для отрицательного кэширования NODATA настройте здесь SOA.",
          example:
            "{qname} 300 {qclass} SOA ns.example. hostmaster.example. 1 7200 1800 86400 300",
        },
        "authorities[]": {
          label: "Введите значение",
          example:
            "{qname} 300 {qclass} SOA ns.example. hostmaster.example. 1 7200 1800 86400 300",
        },
        additionals: {
          label: "Дополнительные записи",
          description: "Одна RR в формате файла зоны на элемент.",
          example: "mail.example.com. 300 IN A 192.0.2.25",
        },
        "additionals[]": {
          label: "Введите значение",
          example: "mail.example.com. 300 IN A 192.0.2.25",
        },
        short_circuit: {
          label: "Останавливать после формирования ответа",
          description:
            "По умолчанию останавливает текущую цепочку исполнителей; отключите, чтобы продолжить выполнение последующих правил.",
        },
      },
    },
    redirect: {
      name: "Перенаправление",
      description:
        "Переписывает доменное имя запроса и использует forward для формирования целевого ответа",
      fields: {
        rules: {
          label: "Правила перенаправления",
          description: "Задайте правила перенаправления прямо в конфигурации.",
          example:
            "full:old.example.com new.example.net\ndomain:legacy.example.com modern.example.net\nkeyword:staging staging-gateway.example.net\nregexp:^api[0-9]+\\.legacy\\.example\\.com$ api-gateway.example.net",
        },
        "rules[]": {
          label: "Введите значение",
          example: "full:old.example.com new.example.net",
        },
        files: {
          label: "Файл правил",
          description: "Укажите список внешних файлов правил перенаправления.",
          example: "/etc/oxidns/redirect.txt",
        },
        "files[]": {
          label: "Введите значение",
          example: "/etc/oxidns/redirect.txt",
        },
      },
    },
    client_ip_from_ecs: {
      name: "IP клиента из ECS",
      description:
        "Использует адрес EDNS Client Subnet как локальный IP клиента запроса для последующих матчеров и регистраторов",
      fields: {
        args: {
          label: "Доверенные IP / CIDR источника",
          description:
            "Использует ECS только если исходный IP клиента входит в этот список разрешённых; пустой args по умолчанию означает 127.0.0.1 и ::1.",
          example: "127.0.0.1\n10.0.0.0/24\n::1",
        },
        "args.$input": {
          label: "IP или CIDR",
          example: "127.0.0.1",
        },
      },
      quickSetup: {
        paramPlaceholder: "127.0.0.1 or 10.0.0.0/24",
      },
    },
    ecs_handler: {
      name: "Обработчик ECS",
      description:
        "Управляет источниками ECS для upstream и сохранением ECS в ответе",
      fields: {
        forward: {
          label: "Сохранять ECS клиента",
          description:
            "Сохраняет существующий ECS; иначе удаляет его и выбирает preset или send для запросов класса IN.",
        },
        send: {
          label: "Формировать ECS из адреса клиента",
          description:
            "Формирует ECS для запросов класса IN из адреса клиента, если существующий ECS не сохранён и preset не задан.",
        },
        preset: {
          label: "Заданный адрес ECS",
          description:
            "Использует фиксированный источник, если существующий ECS не сохранён; имеет приоритет над send и не требует его.",
          example: "203.0.113.10",
        },
        mask4: {
          label: "Длина префикса IPv4",
          description: "Укажите длину префикса ECS для IPv4.",
        },
        mask6: {
          label: "Длина префикса IPv6",
          description: "Укажите длину префикса ECS для IPv6.",
        },
      },
      quickSetup: {
        paramPlaceholder: "203.0.113.10",
      },
    },
    forward_edns0opt: {
      name: "Проброс EDNS0 Opt",
      description: "Переносит указанную EDNS0-опцию из запроса в ответ",
      fields: {
        codes: {
          label: "Код опции",
          description:
            "Задаёт набор кодов EDNS0-опций, которые разрешено копировать из запроса в ответ.",
          example: "10\n12",
        },
        "codes[]": {
          label: "Введите значение",
          example: "10",
        },
      },
      quickSetup: {
        paramPlaceholder: "10,12",
      },
    },
    ttl: {
      name: "TTL",
      description: "Фиксирует, увеличивает или ограничивает TTL ответа",
      fields: {
        fix: {
          label: "Фиксированный TTL",
          description: "Устанавливает одинаковый TTL для всех записей ответа.",
        },
        min: {
          label: "Нижний предел TTL",
          description: "Задайте нижний предел TTL.",
        },
        max: {
          label: "Верхний предел TTL",
          description: "Задайте верхний предел TTL.",
        },
      },
      quickSetup: {
        paramPlaceholder: "300 / 60-600",
      },
    },
    ip_selector: {
      name: "Селектор IP-адресов",
      description:
        "Сортирует и фильтрует адреса A/AAAA в ответах по результатам замера скорости",
      fields: {
        selection_mode: {
          label: "Режим отбора",
          description: "Задайте политику предпочтения IP-адресов в ответе.",
          options: {
            first_success: "Первый успешный",
            best_within_budget: "Лучший в пределах лимита времени",
            background: "Фоновый",
          },
        },
        probe_methods: {
          label: "Метод замера скорости",
          description:
            "Задайте метод проверки, используемый для оценки IP-адресов в ответе; поддерживаются tcp:<port>, ping, none.",
          example: "ping\nnone",
        },
        "probe_methods[]": {
          label: "Введите значение",
          example: "tcp:443",
        },
        outbound: {
          label: "Профиль исходящих подключений",
          description:
            "Укажите профиль из network.outbound.profiles, чтобы TCP-пробы могли использовать прокси этого профиля.",
          example: "profile-1",
        },
        socks5: {
          label: "SOCKS5-прокси",
          description:
            "Укажите локальный SOCKS5-прокси для TCP-проб; он переопределяет прокси профиля исходящих подключений.",
          example: "127.0.0.1:1080",
        },
        probe_stagger: {
          label: "Смещение замеров скорости (мс)",
          description:
            "Интервалы смещённого запуска между несколькими методами замера скорости.",
        },
        probe_timeout: {
          label: "Тайм-аут одной пробы (мс)",
          description: "Тайм-аут проверки одного IP-адреса.",
        },
        max_wait: {
          label: "Максимальное ожидание (мс)",
          description: "Максимальное время ожидания этого ответа.",
        },
        top_n: {
          label: "Число сохраняемых адресов",
          description:
            "Сохраняет первые N адресов после сортировки; 0 означает только сортировку без удаления.",
        },
        dnssec_policy: {
          label: "Политика DNSSEC",
          description: "Политика обработки ответов, чувствительных к DNSSEC.",
          options: {
            reorder_only: "Только сортировать",
            skip: "Пропускать",
          },
        },
        max_parallel_probes: {
          label: "Максимум одновременных проб",
          description:
            "Максимальное число одновременных проб на уровне плагина.",
        },
        cache: {
          label: "Кэш оценок",
          description: "Настройте кэширование оценок проб IP-адресов.",
        },
        "cache.enabled": {
          label: "Включить кэширование",
          description: "Определяет, включено ли кэширование оценок проб.",
        },
        "cache.size": {
          label: "Ёмкость кэша",
          description: "Целевая ёмкость кэша.",
        },
        "cache.ttl": {
          label: "TTL успешных результатов (с)",
          description: "Время хранения оценок успешных проб.",
        },
        "cache.failure_ttl": {
          label: "TTL ошибок (с)",
          description: "Время хранения оценок неудачных проб.",
        },
      },
      quickSetup: {
        paramPlaceholder: "best_within_budget tcp:443,tcp:80,ping",
      },
      metrics: {
        labels: {
          ip_selector_probe_total: "Пробы",
          ip_selector_probe_latency_count: "Замеры задержки",
          ip_selector_probe_latency_sum_ms: "Суммарная задержка (мс)",
          ip_selector_selected_total: "Отобранные результаты",
          ip_selector_cache_entries: "Записи кэша",
          ip_selector_dropped_probe_total: "Пропущенные пробы",
        },
        help: {
          ip_selector_probe_total:
            "Число проб IP-адресов в разрезе метода и результатов замера скорости.",
          ip_selector_probe_latency_count:
            "Число учтённых замеров задержки успешных проб.",
          ip_selector_probe_latency_sum_ms:
            "Суммарная задержка успешных замеров скорости (в миллисекундах).",
          ip_selector_selected_total:
            "Число результатов отбора по источникам: проба, кэш или резервный вариант.",
          ip_selector_cache_entries:
            "Текущее число записей в кэше оценок проб IP-адресов.",
          ip_selector_dropped_probe_total:
            "Число проб, не запущенных заново из-за ограничений параллелизма или уже выполняющихся проб.",
        },
      },
    },
    prefer_ipv4: {
      name: "Предпочитать IPv4",
      description:
        "Оптимизатор dual-stack: отдаёт предпочтение записям A и подавляет альтернативные AAAA-запросы",
      fields: {
        probe_executor: {
          label: "Исполнитель проб",
          description:
            "Указывает исполнитель, используемый только для внутренней проверки предпочтительного QTYPE.",
          example: "probe_v4",
        },
        cache: {
          label: "Кэшировать статус предпочтения",
          description:
            "Определяет, кэшируется ли статус наличия предпочтительного типа записи.",
        },
        cache_ttl: {
          label: "TTL кэша состояния предпочтения (с)",
          description: "Задайте срок хранения кэша состояния предпочтения.",
        },
      },
    },
    prefer_ipv6: {
      name: "Предпочитать IPv6",
      description:
        "Оптимизатор dual-stack: отдаёт предпочтение записям AAAA и подавляет альтернативные A-запросы",
      fields: {
        probe_executor: {
          label: "Исполнитель проб",
          description:
            "Указывает исполнитель, используемый только для внутренней проверки предпочтительного QTYPE.",
          example: "probe_v6",
        },
        cache: {
          label: "Кэшировать статус предпочтения",
          description:
            "Определяет, кэшируется ли статус наличия предпочтительного типа записи.",
        },
        cache_ttl: {
          label: "TTL кэша состояния предпочтения (с)",
          description: "Задайте срок хранения кэша состояния предпочтения.",
        },
      },
    },
    black_hole: {
      name: "Чёрная дыра",
      description:
        "Формирует локальные ответы перехвата для всех типов запросов в зависимости от режима",
      fields: {
        mode: {
          label: "Режим перехвата",
          description:
            "Задаёт тип ответа перехвата; по умолчанию nxdomain без ips, а при настройке ips — custom.",
          options: {
            nxdomain: "NXDOMAIN",
            nodata: "NODATA",
            null: "Нулевые адреса",
            custom: "Пользовательские адреса",
            refused: "REFUSED",
          },
        },
        ips: {
          label: "Пользовательские возвращаемые адреса",
          description:
            "Задаёт локальные синтетические адреса, возвращаемые в режиме custom.",
          example: "0.0.0.0\n::",
        },
        "ips[]": {
          label: "Введите значение",
          example: "0.0.0.0",
        },
        short_circuit: {
          label: "Останавливать дальнейшее выполнение при срабатывании",
          description:
            "Определяет, следует ли сразу останавливать последующую цепочку исполнителей после формирования ответа перехвата.",
        },
      },
      quickSetup: {
        paramPlaceholder: "nxdomain short_circuit=true",
      },
      metrics: {
        labels: {
          blackhole_block_total: "Перехваты",
        },
        help: {
          blackhole_block_total:
            "Общее число ответов перехвата, сформированных плагином black_hole.",
        },
      },
    },
    drop_resp: {
      name: "Отбросить ответ",
      description: "Очищает ответ в текущем контексте",
      fields: {},
    },
    reverse_lookup: {
      name: "Обратный поиск",
      description:
        "Кэширует соответствия IP → домен и может самостоятельно отвечать на PTR-запросы",
      fields: {
        size: {
          label: "Ёмкость кэша соответствий",
          description: "Задайте верхний предел ёмкости кэша соответствий.",
        },
        handle_ptr: {
          label: "Отвечать на PTR напрямую",
          description:
            "Определяет, отвечать ли на PTR-запросы напрямую из кэша обратного поиска.",
        },
        ttl: {
          label: "TTL соответствий (с)",
          description: "Задаёт TTL кэша соответствий «IP → доменное имя».",
        },
      },
      metrics: {
        labels: {
          reverse_lookup_ptr_hit_total: "Попадания PTR",
          reverse_lookup_ptr_miss_total: "Промахи PTR",
          reverse_lookup_cache_insert_total: "Записано в кэш",
          reverse_lookup_cache_entries: "Записи кэша",
        },
        help: {
          reverse_lookup_ptr_hit_total:
            "Общее число успешных ответов на PTR-запросы из кэша обратного поиска.",
          reverse_lookup_ptr_miss_total:
            "Общее число промахов PTR-запросов в кэше обратного поиска.",
          reverse_lookup_cache_insert_total:
            "Общее число записанных соответствий «IP → доменное имя».",
          reverse_lookup_cache_entries:
            "Число записей в кэше обратного поиска на данный момент.",
        },
      },
    },
    query_summary: {
      name: "Сводка запросов",
      description:
        "Выводит компактную сводку запроса после выполнения последующей цепочки",
      fields: {
        msg: {
          label: "Заголовок журнала",
          description: "Задаёт заголовок сводки в журнале.",
          example: "main pipeline",
        },
      },
      quickSetup: {
        paramPlaceholder: "main pipeline",
      },
    },
    learn_domain: {
      name: "Запоминание доменов",
      description:
        "Записывает запрошенное доменное имя в dynamic_domain_set для динамического запоминания правил",
      fields: {
        provider: {
          label: "Целевой провайдер",
          description: "Указывает целевой провайдер dynamic_domain_set.",
          example: "learned_allow",
        },
        phase: {
          label: "Этап запоминания",
          description:
            "Определяет, выполнять запоминание до последующих исполнителей или после получения ответа.",
          options: {
            before: "До",
            after: "После",
          },
        },
        questions: {
          label: "Вопросы запроса",
          description: "Определяет, запоминать первый вопрос или все вопросы.",
          options: {
            first: "Первый",
            all: "Все",
          },
        },
        qtypes: {
          label: "Типы запросов",
          description: "Запоминать только указанные типы DNS-запросов.",
          example: "HTTPS\nSVCB",
        },
        "qtypes[]": {
          label: "Введите значение",
          example: "A",
        },
        success_only: {
          label: "Только успешный ответ",
          description:
            "Запоминает только при ответе NOERROR; действует только на этапе after.",
        },
        answer_required: {
          label: "Требуется ответ",
          description:
            "Запоминает только если ответ содержит записи ответа; действует только на этапе after.",
        },
        rule_kind: {
          label: "Стратегия запоминания",
          description:
            "Запоминать только имя запроса, имя запроса с поддоменами либо регистрируемый домен с поддоменами.",
          options: {
            full: "Точное имя",
            domain: "Имя и поддомены",
            registrable_domain: "Регистрируемый домен и поддомены",
          },
        },
        async: {
          label: "Асинхронная запись",
          description:
            "Определяет, продолжать ли выполнение сразу после добавления в очередь; при отключении ожидает завершения записи.",
        },
        error_mode: {
          label: "Обработка ошибок",
          description: "Определяет поведение после сбоя запоминания.",
          options: {
            continue: "Продолжить",
            stop: "Остановить",
            fail: "Завершить с ошибкой",
          },
        },
        timeout: {
          label: "Тайм-аут синхронной записи",
          description:
            "Максимальное время ожидания завершения записи провайдером при отключённом async.",
        },
      },
    },
    query_recorder: {
      name: "Регистратор запросов",
      description:
        "Сохраняет запросы, ответы и события пути последовательности в SQLite",
      fields: {
        path: {
          label: "Файл SQLite",
          description: "Указывает путь к файлу SQLite текущего регистратора.",
          example: "./data/query-recorder-main.sqlite",
        },
        queue_size: {
          label: "Размер очереди",
          description:
            "Задаёт ограниченный размер очереди между обработкой запросов и фоновым обработчиком записи.",
        },
        batch_size: {
          label: "Размер партии",
          description:
            "Задаёт, сколько записей записывается в SQLite за одну фоновую партию.",
        },
        flush_interval_ms: {
          label: "Интервал сброса (мс)",
          description:
            "Задаёт интервал сброса партии для фонового обработчика записи.",
        },
        memory_tail: {
          label: "Длина хвоста в памяти",
          description:
            "Задаёт, сколько последних записей хранится в памяти для воспроизведения через stream?tail=n.",
        },
        retention_days: {
          label: "Срок хранения (дн)",
          description:
            "Задаёт, сколько дней хранятся журналы; устаревшие данные периодически удаляются.",
        },
        retention_size: {
          label: "Лимит записей",
          description:
            "Максимальное число сохранённых записей. Старые записи удаляются при достижении лимита или истечении срока хранения. Оставьте поле пустым, чтобы снять ограничение.",
          example: "1000",
        },
        cleanup_interval_hours: {
          label: "Интервал очистки (ч)",
          description:
            "Задаёт, как часто запускается задача очистки устаревших данных.",
        },
        reader_concurrency: {
          label: "Параллелизм чтения",
          description:
            "Ограничивает число одновременно работающих читателей SQLite при чтении данных для API и статистики query_recorder, чтобы всплески запросов WebUI или API не занимали слишком много блокирующих потоков и памяти.",
        },
      },
    },
    metrics_collector: {
      name: "Сборщик метрик",
      description:
        "Собирает лёгкие метрики числа запросов и задержки и экспортирует их в формате Prometheus",
      fields: {
        name: {
          label: "Имя метрики",
          description: "Задаёт тег имени текущего сборщика метрик.",
        },
      },
      quickSetup: {
        paramPlaceholder: "main",
      },
      metrics: {
        labels: {
          query_total: "Всего запросов",
          query_error_total: "Ошибки запросов",
          query_inflight: "В обработке",
          query_latency_count: "Замеры задержки",
          query_latency_sum_ms: "Суммарная задержка (мс)",
        },
        help: {
          query_total: "Общее число DNS-запросов, учтённых сборщиком метрик.",
          query_error_total:
            "Общее число запросов, не давших ответа (ошибки или отсутствие ответа).",
          query_inflight: "Число DNS-запросов, обрабатываемых в данный момент.",
          query_latency_count:
            "Число завершённых запросов, учтённых в статистике задержки.",
          query_latency_sum_ms:
            "Суммарная задержка в миллисекундах для всех завершённых запросов.",
        },
        derived: {
          "latency:query": "Средняя задержка",
          "percent:query_error_total/query_total": "Доля ошибок",
        },
      },
    },
    debug_print: {
      name: "Отладочная печать",
      description: "Выводит объекты запроса и ответа для упрощения диагностики",
      fields: {
        msg: {
          label: "Заголовок журнала",
          description: "Задаёт заголовок вывода в журнале.",
        },
      },
      quickSetup: {
        paramPlaceholder: "cron refresh",
      },
    },
    sleep: {
      name: "Пауза",
      description:
        "Добавляет управляемую асинхронную задержку в цепочку политик",
      fields: {
        duration: {
          label: "Задержка (мс)",
          description:
            "Задаёт дополнительное время асинхронного ожидания текущего запроса на этом исполнителе.",
        },
      },
      quickSetup: {
        paramPlaceholder: "250ms / 2s",
      },
    },
    http_request: {
      name: "HTTP-запрос",
      description:
        "Отправляет вебхуки, аудиторские или связующие запросы во внешние HTTP/HTTPS-сервисы",
      fields: {
        method: {
          label: "HTTP-метод",
          description:
            "Укажите HTTP-метод, например GET, POST, PUT, PATCH, DELETE.",
          options: {
            GET: "GET",
            POST: "POST",
            PUT: "PUT",
            PATCH: "PATCH",
            DELETE: "DELETE",
          },
        },
        url: {
          label: "Целевой URL",
          description: "Целевой URL.",
          example: "https://hooks.example.com/dns",
        },
        phase: {
          label: "Этап срабатывания",
          description:
            "Определяет, отправляются ли запросы до последующих исполнителей или после завершения их работы.",
          options: {
            before: "До",
            after: "После",
          },
        },
        async: {
          label: "Отправлять асинхронно",
          description:
            "Определяет, использовать ли асинхронную фоновую очередь для отправки или синхронно ожидать завершения HTTP-вызова в текущем пути обработки запроса.",
        },
        timeout: {
          label: "Тайм-аут",
          description: "Ограничивает общий тайм-аут одного HTTP-вызова.",
        },
        error_mode: {
          label: "Обработка ошибок",
          description: "Определяет, как обрабатываются HTTP-вызовы при сбое.",
          options: {
            continue: "Продолжить",
            stop: "Остановить",
            fail: "Завершить с ошибкой",
          },
        },
        headers: {
          label: "Заголовки запроса",
          description: "Добавляет заголовки HTTP-запроса.",
          keyPlaceholder: "X-Qname",
          valuePlaceholder: "${qname}",
        },
        query_params: {
          label: "Параметры строки запроса",
          description:
            "Добавляет дополнительные параметры к строке запроса URL.",
          keyPlaceholder: "qname",
          valuePlaceholder: "${qname}",
        },
        body: {
          label: "Необработанное тело",
          description: "Тело запроса в виде необработанной строки.",
          example: "qname=${qname}",
        },
        json: {
          label: "Тело JSON",
          description: "Отправляет тело запроса в формате JSON.",
          example: '{"qname":"${qname}","client_ip":"${client_ip}"}',
        },
        form: {
          label: "Тело формы",
          description:
            "Отправляет форму как application/x-www-form-urlencoded.",
          keyPlaceholder: "qname",
          valuePlaceholder: "${qname}",
        },
        content_type: {
          label: "Content-Type",
          description: "Укажите Content-Type для необработанного args.body.",
        },
        outbound: {
          label: "Профиль исходящих подключений",
          description:
            "Укажите профиль из network.outbound.profiles, чтобы управлять резолвером и настройками прокси.",
          example: "profile-1",
        },
        socks5: {
          label: "SOCKS5-прокси",
          description: "Укажите SOCKS5-прокси.",
          example: "127.0.0.1:1080",
        },
        insecure_skip_verify: {
          label: "Пропустить проверку HTTPS-сертификата",
          description:
            "Определяет, пропускается ли проверка HTTPS-сертификата.",
        },
        max_redirects: {
          label: "Максимальное число перенаправлений",
          description:
            "Ограничивает максимальное число отслеживаемых перенаправлений.",
        },
        queue_size: {
          label: "Размер асинхронной очереди",
          description: "Ёмкость фоновой очереди отправки в асинхронном режиме.",
        },
      },
      metrics: {
        labels: {
          http_request_dispatch_total: "Отправленные запросы",
          http_request_error_total: "Сбои запросов",
          http_request_dropped_total: "Отброшено из очереди",
        },
        help: {
          http_request_dispatch_total:
            "Общее число HTTP-запросов, выполненных исполнителем http_request.",
          http_request_error_total:
            "Общее число сбоев HTTP-запросов (ошибка формирования, отправки или асинхронной доставки).",
          http_request_dropped_total:
            "Общее число HTTP-запросов, отброшенных из-за переполнения или закрытия асинхронной очереди.",
        },
      },
    },
    script: {
      name: "Скрипт",
      description:
        "Выполняет внешние команды и добавляет стабильные поля в DnsContext",
      fields: {
        command: {
          label: "Команда",
          description: "Путь или имя выполняемой команды.",
          example: "bash",
        },
        args: {
          label: "Параметры команды",
          description: "Массив параметров, передаваемых команде.",
          example: "/etc/oxidns/notify.sh\n${qname}",
        },
        "args[]": {
          label: "Введите значение",
          example: "/etc/oxidns/notify.sh",
        },
        env: {
          label: "Переменные окружения",
          description:
            "Пары «ключ–значение», добавляемые к переменным окружения дочернего процесса.",
          keyPlaceholder: "FDNS_QNAME",
          valuePlaceholder: "${qname}",
        },
        cwd: {
          label: "Рабочий каталог",
          description: "Укажите рабочий каталог, в котором запускается скрипт.",
          example: "/etc/oxidns",
        },
        timeout: {
          label: "Тайм-аут",
          description: "Ограничивает время выполнения одного скрипта.",
        },
        error_mode: {
          label: "Обработка ошибок",
          description:
            "Определяет, что делать при сбое скрипта или истечении тайм-аута.",
          options: {
            continue: "Продолжить",
            stop: "Остановить",
            fail: "Завершить с ошибкой",
          },
        },
        max_output_bytes: {
          label: "Максимум байт вывода",
          description:
            "Ограничивает объём захвата stdout / stderr; избыточная часть только помечается как усечённая.",
        },
      },
      metrics: {
        labels: {
          script_run_total: "Запуски",
          script_success_total: "Успешные запуски",
          script_error_total: "Неудачные запуски",
          script_timeout_total: "Тайм-ауты",
        },
        help: {
          script_run_total:
            "Общее число внешних команд, запущенных исполнителем script.",
          script_success_total:
            "Общее число штатных завершений внешней команды (код выхода 0).",
          script_error_total:
            "Общее число сбоев выполнения внешней команды (ненулевой код выхода или ошибка времени выполнения).",
          script_timeout_total:
            "Общее число внешних команд, завершённых из-за тайм-аута.",
        },
      },
    },
    ipset: {
      name: "IPSet",
      description: "Записывает IP-адреса из ответа в Linux ipset",
      fields: {
        set_name4: {
          label: "Имя ipset для IPv4",
          description:
            "Указывает имя ipset, в который записываются IPv4-адреса.",
        },
        set_name6: {
          label: "Имя ipset для IPv6",
          description:
            "Указывает имя ipset, в который записываются IPv6-адреса.",
        },
        mask4: {
          label: "Длина префикса IPv4",
          description:
            "Указывает длину префикса, используемую при записи IPv4-адресов в ipset.",
        },
        mask6: {
          label: "Длина префикса IPv6",
          description:
            "Указывает длину префикса, используемую при записи IPv6-адресов в ipset.",
        },
      },
      quickSetup: {
        paramPlaceholder: "oxidns_v4,inet,24 oxidns_v6,inet6,64",
      },
      metrics: {
        labels: {
          ipset_entries_total: "Поставлено в очередь",
          ipset_dropped_total: "Отброшенные партии",
          ipset_write_total: "Записано в ipset",
          ipset_write_error_total: "Ошибки записи",
        },
        help: {
          ipset_entries_total:
            "Общее число IP-записей, поставленных в очередь на запись в ipset.",
          ipset_dropped_total:
            "Общее число партий, отброшенных из-за переполнения очереди записи.",
          ipset_write_total:
            "Общее число IP-записей, успешно записанных в ipset через netlink.",
          ipset_write_error_total:
            "Общее число сбоев записи ipset через netlink.",
        },
      },
    },
    nftset: {
      name: "NFTSet",
      description: "Записывает IP-адреса из ответа в набор nftables Linux",
      fields: {
        ipv4: {
          label: "Цель IPv4",
          description: "Задайте целевой набор nftables для IPv4.",
        },
        "ipv4.table_family": {
          label: "Семейство таблицы",
          example: "ip",
        },
        "ipv4.table_name": {
          label: "Имя таблицы",
          example: "mangle",
        },
        "ipv4.set_name": {
          label: "Имя набора",
          example: "dns_v4",
        },
        "ipv4.mask": {
          label: "Длина префикса",
          example: "24",
        },
        ipv6: {
          label: "Цель IPv6",
          description: "Задайте целевой набор nftables для IPv6.",
        },
        "ipv6.table_family": {
          label: "Семейство таблицы",
          example: "ip6",
        },
        "ipv6.table_name": {
          label: "Имя таблицы",
          example: "mangle",
        },
        "ipv6.set_name": {
          label: "Имя набора",
          example: "dns_v6",
        },
        "ipv6.mask": {
          label: "Длина префикса",
          example: "24",
        },
        table_family4: {
          label: "Семейство таблицы IPv4",
          description:
            "Задайте семейство таблицы nftables для IPv4 в режиме совместимости.",
        },
        table_name4: {
          label: "Имя таблицы IPv4",
          description:
            "Задайте имя таблицы nftables для IPv4 в режиме совместимости.",
        },
        set_name4: {
          label: "Имя набора IPv4",
          description: "Задайте имя набора IPv4 в режиме совместимости.",
        },
        mask4: {
          label: "Длина префикса IPv4",
          description: "Задайте длину префикса IPv4 в режиме совместимости.",
        },
        table_family6: {
          label: "Семейство таблицы IPv6",
          description:
            "Задайте семейство таблицы nftables для IPv6 в режиме совместимости.",
        },
        table_name6: {
          label: "Имя таблицы IPv6",
          description:
            "Задайте имя таблицы nftables для IPv6 в режиме совместимости.",
        },
        set_name6: {
          label: "Имя набора IPv6",
          description: "Задайте имя набора IPv6 в режиме совместимости.",
        },
        mask6: {
          label: "Длина префикса IPv6",
          description: "Задайте длину префикса IPv6 в режиме совместимости.",
        },
      },
      quickSetup: {
        paramPlaceholder: "ip,mangle,dns_v4,ipv4_addr,24",
      },
      metrics: {
        labels: {
          nftset_entries_total: "Поставлено в очередь",
          nftset_dropped_total: "Отброшенные партии",
          nftset_write_total: "Записано в nftset",
          nftset_write_error_total: "Ошибки записи",
        },
        help: {
          nftset_entries_total:
            "Общее число IP-префиксов, поставленных в очередь на запись в nftset.",
          nftset_dropped_total:
            "Общее число партий, отброшенных из-за переполнения очереди записи.",
          nftset_write_total:
            "Общее число IP-префиксов, успешно записанных в nftables через netlink.",
          nftset_write_error_total:
            "Общее число сбоев записи nftset через netlink.",
        },
      },
    },
    ros_route: {
      name: "Маршрут RouterOS",
      description:
        "Синхронизирует IP-адреса ответа как статические маршруты (по одному на IP) в таблице маршрутизации RouterOS",
      fields: {
        address: {
          label: "Адрес API RouterOS",
          example: "172.16.1.1:8728",
        },
        username: { label: "Имя пользователя" },
        password: { label: "Пароль" },
        tls: {
          label: "TLS",
          description: "Включает RouterOS API-SSL, обычно на порту 8729.",
        },
        "tls.server_name": { label: "Имя сервера" },
        "tls.ca": { label: "Файл пользовательского CA" },
        "tls.insecure": { label: "Пропустить проверку сертификата" },
        connect_timeout: { label: "Тайм-аут подключения" },
        send_timeout: { label: "Тайм-аут отправки" },
        receive_timeout: { label: "Тайм-аут приёма" },
        async: { label: "Асинхронная отправка" },
        wait_timeout: {
          label: "Тайм-аут синхронного ожидания",
          description:
            "Применяется только когда async отключён; принятая задача продолжает выполняться в фоне после истечения тайм-аута.",
        },
        queue_capacity: {
          label: "Ёмкость очереди",
          description:
            "Ограничивает число различных ключей маршрутов отдельно во входящей очереди и в очереди повторных попыток.",
        },
        routing_table: { label: "Таблица маршрутизации", example: "via_proxy" },
        gateway4: { label: "Шлюз IPv4", example: "192.168.88.2@main" },
        gateway6: { label: "Шлюз IPv6", example: "fe80::2%ether1" },
        distance: { label: "Дистанция маршрута" },
        scope: { label: "Область действия маршрута" },
        target_scope: { label: "Область действия следующего перехода" },
        comment_prefix: { label: "Префикс комментария" },
        persistent: {
          label: "Постоянные маршруты",
          description:
            "Желаемое состояние восстанавливается при запуске и сверяется каждые 180 секунд; динамические маршруты исключены.",
        },
        "persistent.ips": {
          label: "IP / CIDR",
          description:
            "Задайте постоянные маршруты IP или CIDR прямо в конфигурации.",
          example: "1.1.1.1\n100.64.1.0/24",
        },
        "persistent.ips[]": { label: "Значение", example: "1.1.1.1" },
        "persistent.files": {
          label: "Файлы",
          description:
            "Загружает постоянные маршруты IP или CIDR из внешних файлов.",
          example: "/etc/oxidns/persistent_routes.txt",
        },
        "persistent.files[]": {
          label: "Значение",
          example: "/etc/oxidns/persistent_routes.txt",
        },
        min_ttl: { label: "Минимальный TTL динамического маршрута" },
        max_ttl: { label: "Максимальный TTL динамического маршрута" },
        fixed_ttl: {
          label: "Фиксированный TTL динамического маршрута",
          description:
            "Установите 0, чтобы отключить истечение по времени; динамические маршруты обновляются только новыми наблюдениями DNS.",
        },
        conntrack_guard: {
          label: "Защита по conntrack",
          description:
            "Перед удалением истёкших динамических маршрутов до узлов проверяются точные целевые IP; при наличии соединения удаление откладывается.",
        },
        cleanup_on_shutdown: {
          label: "Очищать при завершении работы",
          description:
            "Применяется также при перезагрузке на уровне приложения, которая использует семантику shutdown/restart и не передаёт ожидающие наблюдения от старого экземпляра новому.",
        },
      },
      metrics: {
        labels: {
          ros_route_observe_total: "Наблюдения адресов",
          ros_route_dropped_total: "Отброшено асинхронно",
          ros_route_sync_error_total: "Сбои в синхронном режиме",
          ros_route_sync_timeout_total: "Тайм-ауты в синхронном режиме",
          ros_route_write_success_total: "Успешные записи",
          ros_route_write_error_total: "Неудачные записи",
          ros_route_last_write_success_timestamp_seconds:
            "Последняя успешная запись",
          ros_route_delete_deferred_total: "Отложенные удаления",
          ros_route_connection_check_error_total: "Ошибки проверки соединений",
          ros_route_pending_observations: "Ожидающие наблюдения",
          ros_route_managed_entries: "Управляемые маршруты",
          ros_route_coalesced_total: "Объединённые наблюдения",
          ros_route_reconnect_total: "Переподключения",
          ros_route_connect_attempt_total: "Попытки подключения",
          ros_route_backoff_total: "Отсрочки повтора",
          ros_route_reconcile_error_total: "Ошибки сверки",
          ros_route_last_reconcile_success_timestamp_seconds:
            "Последняя успешная сверка",
          ros_route_degraded: "Деградация соединения",
          ros_route_cleanup_error_total: "Ошибки очистки",
        },
        help: {
          ros_route_observe_total:
            "Общее число наблюдений адресов, переданных менеджеру маршрутов RouterOS.",
          ros_route_dropped_total:
            "Общее число наблюдений, отброшенных из-за недоступности асинхронной очереди.",
          ros_route_sync_error_total:
            "Общее число синхронных наблюдений, завершившихся с ошибкой в менеджере маршрутов RouterOS.",
          ros_route_sync_timeout_total:
            "Общее число синхронных наблюдений, для которых истёк тайм-аут ожидания завершения работы менеджера.",
          ros_route_write_success_total:
            "Общее число успешных операций вставки/обновления маршрутов RouterOS.",
          ros_route_write_error_total:
            "Общее число неудачных операций вставки/обновления маршрутов RouterOS.",
          ros_route_last_write_success_timestamp_seconds:
            "Unix-время последней успешной операции вставки/обновления маршрута RouterOS.",
          ros_route_delete_deferred_total:
            "Общее число отложенных удалений маршрутов, поскольку в conntrack RouterOS ещё есть целевое соединение.",
          ros_route_connection_check_error_total:
            "Общее число сбоев запросов к conntrack RouterOS при удалении маршрутов.",
          ros_route_pending_observations:
            "Текущее число объединённых наблюдений, ожидающих обработки менеджером.",
          ros_route_managed_entries:
            "Число записей маршрутов, которые менеджер содержит в данный момент.",
          ros_route_coalesced_total:
            "Общее число наблюдений маршрутов, объединённых с существующим ключом маршрута в очереди сообщений (mailbox).",
          ros_route_reconnect_total:
            "Общее число успешных переподключений транспорта RouterOS.",
          ros_route_connect_attempt_total:
            "Общее число попыток подключения транспорта RouterOS.",
          ros_route_backoff_total:
            "Общее число запусков отсрочки повтора транспорта RouterOS.",
          ros_route_reconcile_error_total:
            "Общее число неудачных попыток сверки постоянных маршрутов.",
          ros_route_last_reconcile_success_timestamp_seconds:
            "Unix-время последней успешной сверки постоянных маршрутов.",
          ros_route_degraded:
            "Показывает, находится ли транспорт RouterOS в состоянии деградации.",
          ros_route_cleanup_error_total:
            "Общее число записей маршрутов, для которых не удалось выполнить очистку при завершении работы.",
        },
      },
    },
    ros_address_list: {
      name: "Список адресов RouterOS",
      description:
        "Синхронизирует IP-адреса ответа в списке адресов, используемом правилами firewall, mangle или маршрутизации",
      fields: {
        address: {
          label: "Адрес API RouterOS",
          description:
            "Укажите адрес службы API RouterOS, обычно в виде host:port.",
          example: "172.16.1.1:8728",
        },
        username: {
          label: "Имя пользователя",
          description: "Укажите имя пользователя для входа в API RouterOS.",
        },
        password: {
          label: "Пароль",
          description: "Укажите пароль для входа в API RouterOS.",
        },
        tls: {
          label: "TLS",
          description: "Включает RouterOS API-SSL, обычно на порту 8729.",
        },
        "tls.server_name": { label: "Имя сервера" },
        "tls.ca": { label: "Файл пользовательского CA" },
        "tls.insecure": { label: "Пропустить проверку сертификата" },
        connect_timeout: {
          label: "Тайм-аут подключения",
          description:
            "Максимальное время ожидания установления соединения с API RouterOS в секундах.",
        },
        send_timeout: {
          label: "Тайм-аут отправки",
          description:
            "Максимальное время ожидания отправки одной команды API RouterOS в секундах.",
        },
        receive_timeout: {
          label: "Тайм-аут приёма",
          description:
            "Максимальное время ожидания следующей части ответа API RouterOS в секундах.",
        },
        async: {
          label: "Асинхронная отправка",
          description: "Определяет, выполняется ли запись адресов асинхронно.",
        },
        wait_timeout: {
          label: "Тайм-аут синхронного ожидания",
          description:
            "Применяется только когда async отключён; принятая задача продолжает выполняться в фоне после истечения тайм-аута.",
        },
        queue_capacity: {
          label: "Ёмкость очереди",
          description:
            "Ограничивает число различных IP-адресов отдельно во входящей очереди и в очереди повторных попыток.",
        },
        address_list4: {
          label: "Список адресов IPv4",
          description:
            "Указывает имя списка адресов, в который записываются IPv4-адреса.",
        },
        address_list6: {
          label: "Список адресов IPv6",
          description:
            "Указывает имя списка адресов, в который записываются IPv6-адреса.",
        },
        comment_prefix: {
          label: "Префикс комментария",
          description:
            "Указывает префикс комментария, который плагин использует при добавлении записей в RouterOS.",
        },
        persistent: {
          label: "Постоянные адреса",
          description:
            "Желаемое состояние восстанавливается при запуске и сверяется каждые 180 секунд; динамические записи исключены.",
        },
        "persistent.ips": {
          label: "IP / CIDR",
          description:
            "Задайте постоянные IP или сегменты CIDR прямо в конфигурации.",
          example: "1.1.1.1\n100.64.1.0/24",
        },
        "persistent.ips[]": {
          label: "Введите значение",
          example: "1.1.1.1",
        },
        "persistent.files": {
          label: "Файлы",
          description: "Загружает набор постоянных адресов из внешнего файла.",
          example: "/etc/oxidns/persistent_ips.txt",
        },
        "persistent.files[]": {
          label: "Введите значение",
          example: "/etc/oxidns/persistent_ips.txt",
        },
        min_ttl: {
          label: "Минимальный TTL динамической записи",
          description:
            "Задаёт минимальный TTL для динамических записей адресов.",
        },
        max_ttl: {
          label: "Максимальный TTL динамической записи",
          description:
            "Задаёт максимальный TTL для динамических записей адресов.",
        },
        fixed_ttl: {
          label: "Фиксированный TTL динамических записей",
          description:
            "Задаёт фиксированный TTL для динамических записей; обновление запускают только новые наблюдения DNS.",
        },
        cleanup_on_shutdown: {
          label: "Очищать при завершении работы",
          description:
            "Определяет очистку при штатном завершении работы и перезагрузке на уровне приложения. Перезагрузка использует семантику shutdown/restart и не передаёт ожидающие наблюдения от старого экземпляра новому.",
        },
      },
      metrics: {
        labels: {
          ros_address_list_observe_total: "Наблюдения адресов",
          ros_address_list_dropped_total: "Отброшено асинхронно",
          ros_address_list_sync_error_total: "Сбои в синхронном режиме",
          ros_address_list_sync_timeout_total: "Тайм-ауты в синхронном режиме",
          ros_address_list_write_success_total: "Успешные записи",
          ros_address_list_write_error_total: "Неудачные записи",
          ros_address_list_last_write_success_timestamp_seconds:
            "Последняя успешная запись",
          ros_address_list_pending_observations: "Ожидающие наблюдения",
          ros_address_list_managed_entries: "Управляемые записи",
          ros_address_list_coalesced_total: "Объединённые наблюдения",
          ros_address_list_reconnect_total: "Переподключения",
          ros_address_list_connect_attempt_total: "Попытки подключения",
          ros_address_list_backoff_total: "Отсрочки повтора",
          ros_address_list_reconcile_error_total: "Ошибки сверки",
          ros_address_list_last_reconcile_success_timestamp_seconds:
            "Последняя успешная сверка",
          ros_address_list_degraded: "Деградация соединения",
          ros_address_list_cleanup_error_total: "Ошибки очистки",
        },
        help: {
          ros_address_list_observe_total:
            "Общее число наблюдений адресов, переданных менеджеру списков адресов RouterOS.",
          ros_address_list_dropped_total:
            "Общее число наблюдений, отброшенных в асинхронном режиме из-за переполнения очереди или закрытия канала.",
          ros_address_list_sync_error_total:
            "Общее число наблюдений, завершившихся с ошибкой на стороне менеджера RouterOS в синхронном режиме.",
          ros_address_list_sync_timeout_total:
            "Общее число синхронных наблюдений, для которых истёк тайм-аут ожидания завершения работы менеджера.",
          ros_address_list_write_success_total:
            "Общее число успешных операций вставки/обновления списков адресов RouterOS.",
          ros_address_list_write_error_total:
            "Общее число неудачных операций вставки/обновления списков адресов RouterOS.",
          ros_address_list_last_write_success_timestamp_seconds:
            "Unix-время последней успешной операции вставки/обновления списка адресов RouterOS.",
          ros_address_list_pending_observations:
            "Текущее число объединённых наблюдений, ожидающих обработки менеджером.",
          ros_address_list_managed_entries:
            "Число записей списков адресов, которые менеджер содержит в данный момент.",
          ros_address_list_degraded:
            "Показывает, находится ли транспорт RouterOS в состоянии деградации.",
        },
      },
    },
    upgrade: {
      name: "Обновление",
      description: "Выполняет процесс обновления OxiDNS",
      fields: {
        force: {
          label: "Принудительное обновление",
          description:
            "Даже если целевой релиз не новее текущей версии, загрузка, проверка и замена будут выполнены.",
        },
        cleanup: {
          label: "Очищать кэш после обновления",
          description:
            "Очищает cache_dir и backup_dir после успешного обновления.",
        },
        repository: {
          label: "Репозиторий GitHub",
          description: "Репозиторий GitHub.",
        },
        asset: {
          label: "Артефакт релиза",
          description:
            "Имя артефакта релиза; auto выберет архив по текущей платформе и версии сборки.",
        },
        bundle: {
          label: "Версия сборки",
          description:
            "Версия сборки, используемая, когда asset — auto; auto следует версии сборки текущего бинарника.",
          options: {
            auto: "Авто",
            full: "Полная",
            standard: "Стандартная",
            minimal: "Минимальная",
          },
        },
        github_token: {
          label: "Токен GitHub",
          description:
            "Персональный токен доступа GitHub; используется для повышения лимитов API или доступа к приватным репозиториям.",
        },
        cache_dir: {
          label: "Каталог кэша загрузок",
          description: "Каталог кэша загрузок.",
          example: "./upgrade/cache",
        },
        backup_dir: {
          label: "Каталог резервных копий",
          description: "Каталог для резервных копий перед заменой.",
          example: "./upgrade/backups",
        },
        webui_dir: {
          label: "Каталог WebUI",
          description:
            "Каталог, в который при обновлении устанавливаются статические ресурсы WebUI.",
          example: "/opt/oxidns/webui",
        },
        skip_webui: {
          label: "Пропустить обновление WebUI",
          description:
            "Пропускать обновление каталога WebUI при применении и заменять только файлы бинарника.",
        },
        no_restart: {
          label: "Пропустить автоматический перезапуск",
          description:
            "При включении успешное обновление не запускает автоматический перезапуск.",
        },
        timeout: {
          label: "Тайм-аут",
          description: "Ограничивает общее время ожидания процесса обновления.",
        },
        outbound: {
          label: "Профиль исходящих подключений",
          description:
            "Укажите профиль из network.outbound.profiles для загрузки обновлений.",
          example: "profile-1",
        },
        socks5: {
          label: "SOCKS5-прокси",
          description: "SOCKS5-прокси, используемый при загрузке обновлений.",
          example: "127.0.0.1:1080",
        },
        insecure_skip_verify: {
          label: "Пропустить проверку HTTPS-сертификата",
          description:
            "Пропускать проверку HTTPS-сертификата при загрузке обновлений.",
        },
      },
      quickSetup: {
        paramPlaceholder: "force=true",
      },
    },
    download: {
      name: "Загрузка",
      description:
        "Загружает HTTP/HTTPS-файлы в локальный каталог и атомарно перезаписывает их",
      fields: {
        downloads: {
          label: "Элементы загрузки",
          description:
            "Загружает один или несколько HTTP/HTTPS-файлов в локальный каталог и перезаписывает целевые файлы только после полной записи нового содержимого.",
          example:
            '[{"url":"https://example.com/geosite.dat","dir":"/etc/oxidns","filename":"geosite.dat"}]',
        },
        "downloads[]": {
          label: "Элементы загрузки",
        },
        "downloads[].url": {
          label: "URL",
          description: "HTTP/HTTPS-URL загрузки.",
          example: "https://example.com/geosite.dat",
        },
        "downloads[].dir": {
          label: "Каталог",
          description: "Каталог назначения для загружаемых элементов.",
          example: "/etc/oxidns",
        },
        "downloads[].filename": {
          label: "Имя файла",
          description: "Целевое имя файла загружаемого элемента.",
          example: "geosite.dat",
        },
        timeout: {
          label: "Тайм-аут",
          description: "Тайм-аут загрузки.",
        },
        retries: {
          label: "Повторы",
          description:
            "Сколько раз повторить загрузку после ошибки соединения, тайм-аута или ошибки сервера; задержка каждый раз удваивается.",
        },
        outbound: {
          label: "Профиль исходящих подключений",
          description:
            "Укажите профиль из network.outbound.profiles, чтобы управлять резолвером и настройками прокси для загрузки.",
          example: "profile-1",
        },
        socks5: {
          label: "SOCKS5-прокси",
          description:
            "Все соединения для загрузки выполняются через этот SOCKS5-прокси.",
          example: "127.0.0.1:1080",
        },
        startup_if_missing: {
          label: "Загружать недостающие файлы при запуске",
          description:
            "При запуске проверяется наличие целевого файла; недостающие элементы автоматически загружаются до инициализации остальных плагинов.",
        },
      },
      quickSetup: {
        paramPlaceholder: "https://example.com/rules.txt /etc/oxidns",
      },
      metrics: {
        labels: {
          download_success_total: "Успешные загрузки",
          download_failure_total: "Неудачные загрузки",
          download_timeout_total: "Тайм-ауты загрузки",
          download_retry_total: "Повторы загрузки",
        },
        help: {
          download_success_total:
            "Общее число успешно завершённых загрузок файлов.",
          download_failure_total:
            "Общее число неудачных загрузок (без учёта тайм-аутов).",
          download_timeout_total:
            "Общее число загрузок файлов, прерванных по тайм-ауту.",
          download_retry_total:
            "Общее число повторных попыток загрузки файлов независимо от результата.",
        },
      },
    },
    reload_provider: {
      name: "Перезагрузка провайдера",
      description: "Обновляет один или несколько провайдеров по тегу",
      fields: {
        args: {
          label: "Ссылка на провайдер",
          description:
            "Выполняет точечную перезагрузку провайдеров по очереди в порядке, указанном в args.",
          example: "$geosite_cn\n$geoip_cn",
        },
        "args[]": {
          example: "geosite_cn",
        },
      },
      quickSetup: {
        paramPlaceholder: "$geosite_cn",
      },
      metrics: {
        labels: {
          reload_provider_reload_total: "Перезагрузки источников данных",
          reload_provider_reload_error_total: "Ошибки перезагрузки",
        },
        help: {
          reload_provider_reload_total:
            "Общее число попыток перезагрузки провайдеров, запущенных этим исполнителем.",
          reload_provider_reload_error_total:
            "Общее число неудачных перезагрузок провайдеров.",
        },
      },
    },
    reload: {
      name: "Перезагрузка",
      description: "Запускает полную перезагрузку на уровне приложения",
      fields: {},
      metrics: {
        labels: {
          reload_trigger_total: "Запуски перезагрузки",
          reload_error_total: "Ошибки перезагрузки",
        },
        help: {
          reload_trigger_total:
            "Общее число полных перезагрузок на уровне приложения, запущенных этим исполнителем.",
          reload_error_total:
            "Общее число сбоев планирования запусков перезагрузки.",
        },
      },
    },
    cron: {
      name: "Cron",
      description:
        "В фоновом режиме запускает группу исполнителей по расписанию cron или фиксированным интервалам",
      fields: {
        jobs: {
          label: "Список задач",
          description: "Задайте одну или несколько фоновых задач.",
          example:
            '[{"name":"refresh_sets","interval":"5m","executors":["$seq_refresh"]}]',
        },
        "jobs[]": {
          label: "Задача",
        },
        "jobs[].name": {
          label: "Имя задачи",
          description:
            "Имя задачи; используется для журналирования и идентификации во время выполнения.",
          example: "refresh_sets",
        },
        "jobs[].schedule": {
          label: "Cron-выражение",
          description:
            "Планирует задачи стандартными cron-выражениями из пяти полей.",
          example: "0 */6 * * *",
        },
        "jobs[].interval": {
          label: "Фиксированный интервал",
          description: "Планирует задачи простыми фиксированными интервалами.",
          example: "5m",
        },
        "jobs[].executors": {
          label: "Исполнители",
          description:
            "Задаёт список исполнителей, выполняемых последовательно при срабатывании задачи.",
          example: "$seq_refresh\ndebug_print cron refresh",
        },
        "jobs[].executors.$executor_ref": {
          label: "Ссылка на исполнитель",
          example: "seq_refresh",
        },
        "jobs[].executors.$input": {
          label: "Введите значение",
          example: "debug_print cron refresh",
        },
        timezone: {
          label: "Часовой пояс",
          description:
            "Укажите часовой пояс для всех задач расписания текущего плагина cron.",
          example: "Asia/Shanghai",
        },
      },
      metrics: {
        labels: {
          cron_job_run_total: "Запуски задач",
          cron_job_skipped_total: "Пропуски из-за наложения",
          cron_executor_error_total: "Сбои исполнителя",
        },
        help: {
          cron_job_run_total: "Общее число запусков задачи cron.",
          cron_job_skipped_total:
            "Общее число пропусков этого срабатывания, поскольку предыдущий запуск ещё не завершился.",
          cron_executor_error_total:
            "Общее число сбоев исполнителей во время выполнения задачи Cron.",
        },
      },
    },
    any_match: {
      name: "Любое совпадение",
      description:
        "Объединяет несколько матчеров и возвращает true, если сработал хотя бы один",
      fields: {
        args: {
          label: "Выражение сопоставления",
          description:
            "Одно выражение матчера на строку; поддерживаются $tag, сокращённые выражения и отрицание !",
          example: "$match_tag\nqname domain:example.com\n!$blocked",
        },
        "args.$matcher_ref": {
          label: "Ссылка на матчер",
          example: "match_tag",
        },
        "args.$input": {
          label: "Введите значение",
          example: "qname domain:example.com",
        },
      },
    },
    qname: {
      name: "QName",
      description: "Сопоставляет доменное имя из запроса",
      fields: {
        args: {
          label: "Правила доменных имён",
          description: "Задайте источник правил сопоставления доменных имён.",
          example:
            "full:login.example.com\ndomain:example.com\nkeyword:cdn\nregexp:^api[0-9]+\\.example\\.net$\n$core_domains\n&/etc/oxidns/domains.txt",
        },
        "args.$provider_ref": {
          label: "Ссылка на провайдер",
          example: "core_domains",
        },
        "args.$input": {
          label: "Введите значение",
          example: "regexp:^api[0-9]+\\.example\\.net$",
        },
      },
      quickSetup: {
        paramPlaceholder: "$domain_set",
      },
    },
    question: {
      name: "Вопрос (Question)",
      description:
        "Сопоставляет секцию Question запроса по семантике contains_question провайдера",
      fields: {
        args: {
          label: "Ссылка на провайдер",
          description:
            "Используйте форму $provider_tag, чтобы указать провайдер, реализующий contains_question.",
          example: "$ad_rules\n$shared_domains",
        },
        "args[]": {
          label: "Ссылка на провайдер",
          example: "ad_rules",
        },
      },
      quickSetup: {
        paramPlaceholder: "$ad_rules",
      },
    },
    qtype: {
      name: "QType",
      description: "Сопоставляет QTYPE запроса",
      fields: {
        args: {
          label: "QTYPE в текстовом или числовом виде",
          description:
            "Задайте набор типов запросов, которые могут сработать; поддерживаются текстовые обозначения, такие как A/AAAA, и соответствующие числовые значения.",
          example: "A\nAAAA\n1\n28",
        },
        "args[]": {
          label: "Введите значение",
          example: "A",
        },
      },
      quickSetup: {
        paramPlaceholder: "A,AAAA or 1,28",
      },
    },
    qclass: {
      name: "QClass",
      description: "Сопоставляет QCLASS запроса",
      fields: {
        args: {
          label: "QCLASS в текстовом или числовом виде",
          description:
            "Задайте набор классов запросов, которые могут сработать; поддерживаются текстовые обозначения, такие как IN/CH, и соответствующие числовые значения.",
          example: "IN\n1",
        },
        "args[]": {
          label: "Введите значение",
          example: "IN",
        },
      },
      quickSetup: {
        paramPlaceholder: "IN or 1",
      },
    },
    edns0opt: {
      name: "Опция EDNS0",
      description:
        "Проверяет наличие опций EDNS0 в записи OPT запроса или ответа.",
      fields: {
        codes: {
          label: "Коды опций",
          description:
            "Укажите хотя бы один код EDNS0. Допустимы целые числа и десятичные строки от 0 до 65535.",
          example: "8\n12",
        },
        "codes[]": {
          label: "Введите значение",
          example: "8",
        },
        require: {
          label: "Условие совпадения",
          description:
            "Для any достаточно одного кода. Для all нужны все указанные коды.",
          options: {
            any: "Любой",
            all: "Все",
          },
        },
        source: {
          label: "Источник",
          description: "Выберите запись OPT запроса или ответа.",
          options: {
            request: "Запрос",
            response: "Ответ",
          },
        },
      },
      quickSetup: {
        paramPlaceholder: "8,12",
      },
    },
    client_ip: {
      name: "IP клиента",
      description: "Сопоставляет исходный IP-адрес клиента",
      fields: {
        args: {
          label: "IP / CIDR / ip_set",
          description:
            "Задайте условия сопоставления исходного адреса клиента.",
          example: "192.168.0.0/16\n$lan_ip_set",
        },
        "args.$provider_ref": {
          label: "Ссылка на провайдер",
          example: "lan_ip_set",
        },
        "args.$input": {
          label: "Введите значение",
          example: "192.168.0.0/16",
        },
      },
      quickSetup: {
        paramPlaceholder: "$lan_ip_set",
      },
    },
    resp_ip: {
      name: "IP из ответа",
      description: "Сопоставляет IP-адреса A/AAAA в записях ответа",
      fields: {
        args: {
          label: "IP / CIDR / ip_set",
          description: "Задайте условия сопоставления адресов в ответе.",
          example: "100.64.0.0/10\n$special_targets",
        },
        "args.$provider_ref": {
          label: "Ссылка на провайдер",
          example: "special_targets",
        },
        "args.$input": {
          label: "Введите значение",
          example: "100.64.0.0/10",
        },
      },
      quickSetup: {
        paramPlaceholder: "$ip_set",
      },
    },
    ptr_ip: {
      name: "PTR IP",
      description:
        "Сопоставляет имя, полученное при обратном разрешении IP-адреса (PTR)",
      fields: {
        args: {
          label: "IP / CIDR / ip_set",
          description:
            "Задайте условия сопоставления адресов для обратной PTR-проверки.",
          example: "192.168.0.0/16\n$lan_ip_set",
        },
        "args.$provider_ref": {
          label: "Ссылка на провайдер",
          example: "lan_ip_set",
        },
        "args.$input": {
          label: "Введите значение",
          example: "192.168.0.0/16",
        },
      },
      quickSetup: {
        paramPlaceholder: "$lan_ip_set",
      },
    },
    cname: {
      name: "CNAME",
      description: "Сопоставляет целевое доменное имя CNAME в ответе",
      fields: {
        args: {
          label: "Правила CNAME",
          description:
            "Задаёт источник правил сопоставления целевых доменных имён CNAME в ответе.",
          example:
            "full:alias.example.com\ndomain:example.com\nkeyword:cdn\nregexp:^edge[0-9]+\\.example\\.net$\n$core_domains\n&/etc/oxidns/cnames.txt",
        },
        "args.$provider_ref": {
          label: "Ссылка на провайдер",
          example: "core_domains",
        },
        "args.$input": {
          label: "Введите значение",
          example: "regexp:^edge[0-9]+\\.example\\.net$",
        },
      },
      quickSetup: {
        paramPlaceholder: "$domain_set",
      },
    },
    rcode: {
      name: "RCode",
      description: "Сопоставляет текущий RCODE ответа",
      fields: {
        args: {
          label: "RCODE в текстовом или числовом виде",
          description:
            "Задаёт набор кодов ответа, которые могут сработать; поддерживаются текстовые обозначения, такие как SERVFAIL/NXDOMAIN, и соответствующие числовые значения.",
          example: "NOERROR\nSERVFAIL\nNXDOMAIN\n0\n2\n3",
        },
        "args[]": {
          label: "Введите значение",
          example: "NOERROR",
        },
      },
      quickSetup: {
        paramPlaceholder: "SERVFAIL,NXDOMAIN or 2,3",
      },
    },
    has_cname: {
      name: "Есть CNAME",
      description:
        "Срабатывает, если секция Answer ответа содержит запись CNAME",
      fields: {},
    },
    has_resp: {
      name: "Есть ответ",
      description: "Срабатывает, если в контексте уже есть ответ",
      fields: {},
    },
    has_wanted_ans: {
      name: "Есть искомый ответ",
      description:
        "Срабатывает, если ответ содержит запись, соответствующую QTYPE запроса",
      fields: {},
    },
    mark: {
      name: "Метка",
      description: "Сопоставляет набор меток в контексте",
      fields: {
        args: {
          label: "Метки",
          description: "Задаёт набор меток, которые могут сработать.",
          example: "100\n200",
        },
        "args[]": {
          label: "Введите значение",
          example: "100",
        },
      },
      quickSetup: {
        paramPlaceholder: "100,200",
      },
    },
    env: {
      name: "Окружение",
      description: "Сопоставляет переменные окружения процесса",
      fields: {
        args: {
          label: "Условия на переменные окружения",
          description:
            "Задайте условия на переменные окружения, которые должны выполняться одновременно.",
          example: "PROFILE=prod\nFEATURE_X",
        },
        "args[]": {
          label: "Введите значение",
          example: "PROFILE=prod",
        },
      },
      quickSetup: {
        paramPlaceholder: "PROFILE=prod FEATURE_X",
      },
    },
    random: {
      name: "Случайный",
      description: "Срабатывает с заданной вероятностью",
      fields: {
        args: {
          label: "Вероятность",
          description: "Задаёт вероятность срабатывания матчера.",
          example: "0.1",
        },
        "args[]": {
          label: "Введите значение",
          example: "0.1",
        },
      },
      quickSetup: {
        paramPlaceholder: "0.1",
      },
    },
    time: {
      name: "Время",
      description:
        "Сопоставляет по часовому поясу, временному окну, дню недели и дню месяца",
      fields: {
        timezone: {
          label: "Часовой пояс",
          description:
            "Оставьте пустым, чтобы использовать часовой пояс системы, или укажите корректный часовой пояс IANA, чтобы оценка политики была явной.",
          example: "Asia/Shanghai",
        },
        periods: {
          label: "Временные окна",
          description:
            "Срабатывает любое совпавшее окно; условия по времени, дню недели и дню месяца в одном окне должны выполняться все вместе.",
          example:
            '[{"start":"09:00","end":"18:00","weekdays":["mon","tue","wed","thu","fri"]}]',
        },
        "periods[]": {
          label: "Временное окно",
        },
        "periods[].start": {
          label: "Время начала",
          description:
            "Используйте формат HH:MM; задавайте вместе со временем окончания.",
          example: "09:00",
        },
        "periods[].end": {
          label: "Время окончания",
          description:
            "Используйте HH:MM; значение раньше времени начала означает переход через полночь.",
          example: "18:00",
        },
        "periods[].weekdays": {
          label: "Дни недели",
          description: "Оставьте пустым, чтобы допустить любой день недели.",
          example: "mon\ntue\nwed\nthu\nfri",
        },
        "periods[].weekdays[]": {
          options: {
            mon: "Понедельник",
            tue: "Вторник",
            wed: "Среда",
            thu: "Четверг",
            fri: "Пятница",
            sat: "Суббота",
            sun: "Воскресенье",
          },
        },
        "periods[].monthdays": {
          label: "Дни месяца",
          description:
            "Введите значения от 1 до 31; оставьте пустым, чтобы допустить любой день.",
          example: "1\n15",
        },
        "periods[].monthdays[]": {
          example: "1",
        },
      },
      quickSetup: {
        paramPlaceholder: "09:00-18:00",
      },
    },
    rate_limiter: {
      name: "Ограничитель скорости",
      description:
        "Ограничивает частоту запросов по алгоритму token bucket на основе IP-адреса клиента",
      fields: {
        qps: {
          label: "QPS",
          description: "Задаёт скорость пополнения токенов в секунду.",
        },
        burst: {
          label: "Ёмкость всплеска",
          description: "Задайте верхний предел ёмкости корзины токенов.",
        },
        mask4: {
          label: "Префикс агрегации IPv4",
          description: "Задайте гранулярность агрегации IPv4-клиентов.",
        },
        mask6: {
          label: "Префикс агрегации IPv6",
          description: "Задайте гранулярность агрегации IPv6-клиентов.",
        },
      },
      quickSetup: {
        paramPlaceholder: "20 40",
      },
      metrics: {
        labels: {
          ratelimit_allowed_total: "Пропущено",
          ratelimit_rejected_total: "Отклонено ограничителем",
        },
        help: {
          ratelimit_allowed_total:
            "Общее число совпадений, прошедших проверку ограничителя (токенов достаточно).",
          ratelimit_rejected_total:
            "Общее число совпадений, отклонённых ограничителем из-за исчерпания токенов.",
        },
        derived: {
          "percent_of_sum:ratelimit_rejected_total/ratelimit_rejected_total+ratelimit_allowed_total":
            "Доля отклонений",
        },
      },
    },
    string_exp: {
      name: "Строковое выражение",
      description: "Универсальный матчер строковых выражений",
      fields: {
        args: {
          label: "Выражение",
          description: "Выражение для универсального строкового матчера.",
          example: "url_path prefix /dns-",
        },
      },
      quickSetup: {
        paramPlaceholder: "url_path prefix /dns-",
      },
    },
    _true: {
      name: "Всегда истинно",
      description:
        "Всегда возвращает истину; может использоваться как условие с гарантированным срабатыванием",
      fields: {},
    },
    _false: {
      name: "Всегда ложно",
      description:
        "Всегда возвращает ложь; может использоваться для временного отключения правила",
      fields: {},
    },
    domain_set: {
      name: "Набор доменов",
      description:
        "Высокопроизводительный набор правил доменных имён, на который могут ссылаться qname, cname и другие матчеры.",
      fields: {
        exps: {
          label: "Правила доменных имён в конфигурации",
          description:
            "Задайте список выражений доменных имён прямо в конфигурации.",
          example:
            "full:login.example.com\ndomain:example.com\nkeyword:cdn\nregexp:^api[0-9]+\\.example\\.net$",
        },
        "exps[]": {
          label: "Введите значение",
          example: "full:login.example.com",
        },
        files: {
          label: "Файл правил доменных имён",
          description: "Укажите список путей к внешним файлам правил.",
          example: "/etc/oxidns/domains.txt",
        },
        "files[]": {
          label: "Введите значение",
          example: "/etc/oxidns/domains.txt",
        },
        sets: {
          label: "Связанные провайдеры",
          description:
            "Указывает другие провайдеры, поддерживающие сопоставление доменных имён.",
          example: "shared_domains\nshared_geosite",
        },
        "sets[]": {
          label: "Ссылка на провайдер",
          example: "shared_domains",
        },
      },
    },
    dynamic_domain_set: {
      name: "Динамический набор доменов",
      description:
        "Доступный для записи локальный файл правил доменов с автоматическим запоминанием и управлением через API",
      fields: {
        path: {
          label: "Файл правил",
          description:
            "Укажите путь к локальному файлу правил, управляемому этим динамическим провайдером.",
          example: "/etc/oxidns/learned-allow.txt",
        },
        bootstrap_rules: {
          label: "Начальные правила",
          description:
            "Начальные правила записываются только если файл правил не существует.",
          example: "full:login.example.com\ndomain:example.com",
        },
        "bootstrap_rules[]": {
          label: "Введите значение",
          example: "full:login.example.com",
        },
        queue_size: {
          label: "Размер очереди",
          description:
            "Задаёт размер очереди записи при автоматическом запоминании.",
        },
        batch_size: {
          label: "Размер партии",
          description: "Задаёт порог сброса партии для фоновых добавлений.",
        },
        flush_interval_ms: {
          label: "Интервал сброса (мс)",
          description:
            "Задаёт запланированный интервал сброса для фоновых добавлений.",
        },
      },
    },
    geosite: {
      name: "Geosite",
      description: "Извлекает набор правил доменных имён из geosite.dat",
      fields: {
        file: {
          label: "geosite.dat",
          description: "Укажите путь к файлу geosite.dat.",
          example: "/etc/oxidns/geosite.dat",
        },
        selectors: {
          label: "Селекторы",
          description:
            "Извлекает правила по коду; также поддерживается синтаксис code@attribute для дополнительной фильтрации по атрибуту.",
          example: "cn\ngeolocation-!cn",
        },
        "selectors[]": {
          label: "Введите значение",
          example: "cn",
        },
      },
    },
    hosts_set: {
      name: "Hosts Set",
      description:
        "Загружает набор правил доменных имён из стандартных файлов hosts",
      fields: {
        files: {
          label: "Файлы hosts",
          description: "Укажите файлы в стандартном формате hosts.",
          example: "/etc/oxidns/hosts.txt",
        },
        "files[]": {
          label: "Введите значение",
          example: "/etc/oxidns/hosts.txt",
        },
        mode: {
          label: "Режим совпадения",
          description:
            "Выберите, совпадает ли только само имя или также его поддомены.",
          options: {
            exact: "Точное совпадение",
            suffix: "С поддоменами",
          },
        },
      },
    },
    adguard_rule: {
      name: "Правило AdGuard",
      description: "Предоставляет подмножество DNS-правил AdGuard Home",
      fields: {
        rules: {
          label: "Правила в конфигурации",
          description: "Предоставляет подмножество DNS-правил AdGuard Home.",
          example: "||ads.example.com^\n@@||safe.ads.example.com^",
        },
        "rules[]": {
          label: "Введите значение",
          example: "||ads.example.com^",
        },
        files: {
          label: "Файл правил",
          description: "Загружает правила из внешнего файла.",
          example: "/etc/oxidns/adguard.txt",
        },
        "files[]": {
          label: "Введите значение",
          example: "/etc/oxidns/adguard.txt",
        },
      },
    },
    ip_set: {
      name: "Набор IP-адресов",
      description:
        "Набор правил IP / CIDR; может использоваться матчерами client_ip, resp_ip, ptr_ip",
      fields: {
        ips: {
          label: "IP / CIDR",
          description:
            "Задайте список правил IP или CIDR прямо в конфигурации.",
          example: "192.168.0.0/16\nfd00::/8",
        },
        "ips[]": {
          label: "Введите значение",
          example: "192.168.0.0/16",
        },
        files: {
          label: "Файл правил IP",
          description: "Укажите список путей к внешним файлам правил IP.",
          example: "/etc/oxidns/ips.txt",
        },
        "files[]": {
          label: "Введите значение",
          example: "/etc/oxidns/ips.txt",
        },
        sets: {
          label: "Связанные провайдеры",
          description: "Указывает другие экземпляры ip_set.",
          example: "shared_ip_set\nshared_geoip",
        },
        "sets[]": {
          label: "Ссылка на провайдер",
          example: "shared_ip_set",
        },
      },
    },
    geoip: {
      name: "GeoIP",
      description: "Извлекает коллекцию IP/CIDR из geoip.dat",
      fields: {
        file: {
          label: "geoip.dat",
          description: "Укажите путь к файлу geoip.dat.",
          example: "/etc/oxidns/geoip.dat",
        },
        selectors: {
          label: "Селекторы",
          description: "Извлекает коллекцию IP/CIDR по коду.",
          example: "cn",
        },
        "selectors[]": {
          label: "Введите значение",
          example: "cn",
        },
      },
    },
  },
} as const satisfies LocaleResourceShape<typeof zhCNPluginDefined>;
