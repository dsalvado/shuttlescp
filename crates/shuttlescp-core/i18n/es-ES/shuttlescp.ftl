# Los textos de la interfaz de ShuttleSCP en español. Traducción automática (IA), aún
# no revisada por una persona hispanohablante: las correcciones son bienvenidas (ver el
# README). Mismos nombres de mensajes que i18n/en-US/shuttlescp.ftl.
#
# Sintaxis de Fluent: https://projectfluent.org/fluent/guide/

-app-name = ShuttleSCP

language-name = Español (traducción automática)

dialog-close = Cerrar

preferences-title = Preferencias
preferences-language = _Idioma de la interfaz:
preferences-restart = Reinicie { -app-name } para usar el nuevo idioma.

status-transfers-unlimited = Archivos: sin límite
status-transfers-limited = Archivos: { $running } de { $limit }
status-transfers-waiting = { $count } en espera
status-speed-down = ↓ { $speed }
status-speed-up = ↑ { $speed }
status-transfers-file-uses = { $name }: { $count ->
    [one] 1 conexión
   *[other] { $count } conexiones
}
status-transfers-file-held = { $name }: en pausa, esperando un hueco
status-transfers-not-started = { $count ->
    [one] 1 archivo más espera para empezar
   *[other] { $count } archivos más esperan para empezar
}
dialog-cancel = Cancelar

quit-title = Salir
quit-question = ¿Salir de { -app-name }?
quit-detail = { $unfinished } Consérvelas para reanudarlas la próxima vez que se conecte, o elimine sus archivos parciales.
quit-running =
    { $count ->
        [one] { $count } transferencia sigue en curso.
       *[other] { $count } transferencias siguen en curso.
    }
quit-paused =
    { $count ->
        [one] { $count } transferencia está en pausa.
       *[other] { $count } transferencias están en pausa.
    }
quit-unfinished = { $count } transferencias no han terminado ({ $running } en curso, { $paused } en pausa).
quit-discard = Eliminar y salir
quit-keep = Conservar y salir

passphrase-export-title = Exportar sitios
passphrase-import-title = Importar sitios
passphrase-export-explain = Las contraseñas guardadas se cifran con una frase de contraseña que usted elige. La necesitará para importar el archivo en otro equipo.
passphrase-import-explain = Este archivo contiene contraseñas cifradas. Introduzca la frase de contraseña con la que se exportó.
passphrase-include = Incluir las contraseñas guardadas
passphrase-new = Frase de contraseña (al menos 8 caracteres)
passphrase-field = Frase de contraseña
passphrase-repeat = Repita la frase de contraseña
passphrase-export = Exportar
passphrase-import = Importar

key-passphrase-title = Frase de contraseña de la clave
key-passphrase-question = La clave { $key } está protegida por una frase de contraseña
key-passphrase-wrong = Esa frase de contraseña no abre la clave. Inténtelo de nuevo.
key-passphrase-explain = Introduzca su frase de contraseña para iniciar sesión con ella.
key-passphrase-save = Guardar la frase de contraseña en el llavero
key-passphrase-unlock = Desbloquear

## An SSH server's questions while logging in, such as a two-factor code
## (challenge_dialog.rs). $server is "user@host".
challenge-title = Iniciar sesión
challenge-question = { $server } pide más datos para iniciar sesión
challenge-explain = Para la autenticación en dos pasos, introduzca el código de su aplicación de autenticación.
challenge-log-in = Iniciar sesión
challenge-show-codes = Mostrar códigos

conflict-title = El archivo ya existe
conflict-question = { $name } ya existe en { $folder }
conflict-existing = Existente:
conflict-new = Nuevo:
conflict-for-all = Hacer lo mismo con los demás archivos existentes
conflict-cancel = Cancelar transferencia
conflict-skip = Omitir
conflict-overwrite = Sobrescribir
conflict-newer = {" "}(más reciente)
key-passphrase-save-tooltip = Guardarla en el llavero del escritorio (cifrada con su contraseña de sesión), para que la clave se abra sin preguntar

update-restart-title = Reiniciar
update-restart-question = ¿Reiniciar con { -app-name } { $version }?
update-restart-running =
    { $count ->
        [one] { $count } transferencia sigue en curso.
       *[other] { $count } transferencias siguen en curso.
    }
update-restart-detail = { $running } { -app-name } puede reiniciarse solo cuando terminen, o ahora: se detienen y podrán reanudarse la próxima vez que se conecte al servidor.
update-later = Más tarde
update-restart-now = Reiniciar ahora
update-when-finished = Al terminar las transferencias
update-check-title = Buscar actualizaciones
update-up-to-date = { -app-name } está actualizado
update-latest = La versión { $version } es la más reciente.
update-check-failed = No se pueden buscar actualizaciones
update-check-error = { $error }.
update-available-title = Actualización disponible
update-available = { -app-name } { $version } está disponible
update-you-have = Tiene la versión { $current }. La nueva versión se publicó el { $date }.
update-whats-new = Novedades de la versión { $version }
update-mac-steps = Descárguela, abra la imagen de disco y arrastre { -app-name } a Aplicaciones, reemplazando esta versión.
update-download = Descargar
update-from-page = Descargue la nueva versión desde la página web de { -app-name }.
update-open-page = Abrir la página de descarga
update-downloading = Descargando...
update-install = Instalar y reiniciar
update-downloading-progress = Descargando... { $done } de { $total }
update-failed = { $error }. Puede descargarla desde la página web de { -app-name }.

menu-file = _Archivo
menu-edit = _Edición
menu-view = _Ver
menu-tools = _Herramientas
menu-window = Ve_ntana
menu-help = Ay_uda
menu-login = _Iniciar sesión…
menu-disconnect = _Desconectar
menu-preferences = _Preferencias…
menu-settings = _Ajustes…
menu-quit = _Salir
menu-theme = Tema
menu-log-level = _Nivel de registro
menu-open-log = _Abrir el archivo de registro
menu-user-guide = _Guía del usuario (en inglés)
menu-check-updates = _Buscar actualizaciones…
menu-auto-updates = Buscar al _iniciar
menu-about = _Acerca de { -app-name }

edit-undo = Deshacer
edit-redo = Rehacer
edit-cut = Cortar
edit-copy = Copiar
edit-paste = Pegar
edit-delete = Eliminar
edit-select-all = Seleccionar todo

not-connected = Sin conexión
new-connection = Nueva conexión
new-connection-tooltip = Conectarse a otro servidor en una pestaña nueva
this-computer-title = Este equipo · { $name }
this-computer = este equipo
status-connected = Conectado a { $name }
status-connected-pair = Conectado a { $left } y { $right }
status-transfers-tooltip = Archivos copiados a la vez, en todas las conexiones, y la velocidad en cada sentido. Haz clic para limitarlos.
status-log-level = Nivel de registro: { $level }
session-activity = Transferencias en curso
session-close = Desconectar y cerrar esta sesión
close-session-title = Cerrar sesión
close-session-question = ¿Cerrar la sesión?
stop-transfers-detail =
    { $count ->
        [one] { $count } transferencia sigue en curso. Se detendrá y podrá reanudarse la próxima vez que se conecte a este servidor.
       *[other] { $count } transferencias siguen en curso. Se detendrán y podrán reanudarse la próxima vez que se conecte a este servidor.
    }
delete-title = Eliminar
delete-detail = Las carpetas se eliminan con todo su contenido. Esta acción no se puede deshacer.

update-notice-available = Actualización disponible: { $version }
update-notice-waiting = La actualización espera a las transferencias
update-notice-restart = Reinicie para terminar la actualización
update-notice-available-tooltip = { -app-name } { $version } está disponible (tiene la { $current }). Haga clic para verla.
update-notice-waiting-tooltip = { -app-name } se reiniciará con la { $version } cuando terminen las transferencias en curso. Haga clic para reiniciar ahora o más tarde.
update-notice-restart-tooltip = { -app-name } { $version } está lista. Haga clic para reiniciar con ella.
update-notice-hide = Ocultar este aviso

limit-title = Archivos copiados a la vez
limit-unlimited = Sin límite
limit-at-most = Como máximo
limit-hint = En todas las conexiones. Los demás archivos esperan su turno, primero la transferencia más antigua.
limit-download-title = Velocidad de descarga
limit-upload-title = Velocidad de subida
limit-speed-unit = MiB/s
limit-fastest = La más rápida vista: { $speed }
limit-fastest-none = La más rápida vista: aún sin medir
limit-speed-hint = En todas las transferencias. Una copia entre dos servidores cuenta como descarga.

relay-tooltip = Los archivos copiados entre los dos servidores pasan por este equipo
relay-to-right = Copiando del servidor de la izquierda al de la derecha
relay-to-left = Copiando del servidor de la derecha al de la izquierda
relay-receiving = Recibiendo del servidor de origen de las copias
relay-sending = Enviando al servidor de destino de las copias

panel-log = Registro
list-queue = Cola
list-completed = Completadas
list-failed = Fallidas
list-queue-tooltip = Transferencias
list-completed-tooltip = Transferencias completadas
list-failed-tooltip = Transferencias fallidas
list-for-connection = { $list } de { $name }
list-not-connected = { $list } (sin conexión)
log-unavailable = El registro en un archivo no está disponible, así que no hay nada que mostrar.

theme-system = Predeterminado del sistema
theme-swatch = Colores de la ventana y de acento
disk-tooltip = Disco

about-title = Acerca de { -app-name }
about-version = Versión { $version } ({ $revision })
about-description = Un cliente gráfico de SFTP, SCP y FTP para Linux, macOS y Windows, inspirado en WinSCP.
about-authors = Por { $authors }
about-license = Software libre: { $license }
about-system-details = Detalles del sistema
about-copy-details = Copiar detalles

pane-gathering = Recopilando información...
pane-gathering-tooltip = Recopilando información
pane-saved-gathering = Lista guardada del { $saved } · recopilando información...
pane-saved-stale = Lista guardada del { $saved }; no se pudieron comprobar los cambios: { $error }
pane-back-tooltip = Atrás (Alt+Izquierda)
pane-forward-tooltip = Adelante (Alt+Derecha)
pane-up-tooltip = Subir a la carpeta que contiene esta (Alt+Arriba, Retroceso)
pane-home-tooltip = Carpeta personal (Alt+Inicio)
pane-refresh-tooltip = Actualizar
pane-items =
    { $count ->
        [one] { $count } elemento
       *[other] { $count } elementos
    }
pane-created = Carpeta { $name } creada
pane-renamed = Renombrado como { $name }
pane-new-folder-title = Nueva carpeta
pane-new-folder-prompt = Crear una carpeta en { $folder }:
pane-new-folder-create = Crear
pane-new-folder-name = Nueva carpeta
pane-rename-title = Renombrar
pane-rename-prompt = Nuevo nombre para { $name }:
pane-open-title = Abrir archivo
pane-open-failed = No se puede abrir { $name }
pane-open-error = { $error }.
pane-column-name = Nombre
pane-column-size = Tamaño
pane-column-modified = Modificado
pane-column-permissions = Permisos
pane-column-owner = Propietario

permissions-title = Permisos
permissions-items = { $count } elementos
permissions-read = Lectura
permissions-write = Escritura
permissions-execute = Ejecución
permissions-owner-row = Propietario
permissions-group-row = Grupo
permissions-others-row = Otros
permissions-number = Número:
permissions-mixed = mixto
permissions-special = Especiales
permissions-setuid = Set-user-ID
permissions-setgid = Set-group-ID
permissions-sticky = Sticky
permissions-owner = Propietario:
permissions-group = Grupo:
permissions-keep = mixto: dejar vacío para conservar
permissions-no-owners = FTP no puede cambiar propietarios
permissions-change = Cambiar
permissions-inside = Aplicar a todo el contenido
permissions-scope-all = Archivos y carpetas
permissions-scope-files = Solo archivos
permissions-scope-folders = Solo carpetas
permissions-x-folders = Ejecución solo en carpetas
permissions-x-folders-hint = Los archivos solo reciben ejecución si ya la tienen: las carpetas se abren sin hacer ejecutable cada archivo
permissions-use-sudo = Cambiar como root (sudo)
permissions-use-sudo-hint = Para archivos que no son suyos: pide la contraseña de sudo si el servidor la necesita
permissions-no-sudo = No se puede usar sudo: { $reason }
permissions-password-title = Contraseña de sudo
permissions-password-prompt = Contraseña de sudo en { $server }:
permissions-password-wrong = sudo no aceptó esa contraseña. Inténtelo de nuevo:
permissions-password-ok = Continuar
permissions-sudo-title = ¿Usar sudo?
permissions-sudo-one = El servidor se negó a cambiar { $name }
permissions-sudo-many = El servidor se negó a cambiar { $count } elementos
permissions-sudo-detail = { $reason }. ¿Intentarlo de nuevo como root, con sudo?
permissions-sudo-confirm = Usar sudo
permissions-changed = { $count ->
        [one] 1 elemento cambiado
       *[other] { $count } elementos cambiados
    }
permissions-failed-many = { $count } elementos sin cambiar: { $error }

pane-transfer =
    { $kind ->
        [upload] _Subir
        [download] _Descargar
       *[copy] _Copiar
    }
pane-transfer-to =
    { $kind ->
        [upload] _Subir a { $name }
        [download] _Descargar a { $name }
       *[copy] _Copiar a { $name }
    }
pane-transfer-in-parts =
    { $kind ->
        [upload] Subida multi_parte a { $name }
        [download] Descarga multi_parte a { $name }
       *[copy] Copia multi_parte a { $name }
    }
pane-move = _Mover
pane-move-to = _Mover a { $name }
pane-menu-new-folder = _Nueva carpeta…
pane-menu-rename = _Renombrar…
pane-menu-permissions = _Permisos…
pane-menu-delete = _Eliminar
pane-menu-refresh = _Actualizar

pane-drop-copy = _Copiar aquí
pane-drop-move = _Mover aquí
pane-drop-cancel = C_ancelar

transfers-resume = Reanudar
transfers-discard = Descartar
transfers-discard-tooltip = Olvidarlas; sus archivos parciales se quedan donde están
transfers-hide-finished = Ocultar archivos terminados
transfers-hide-finished-tooltip = Quitar de la lista los archivos copiados sin problemas, para que los que se están copiando queden arriba
transfers-queue-empty = Cola vacía
transfers-completed-empty = No hay transferencias completadas
transfers-failed-empty = No hay transferencias fallidas
transfers-clear = Vaciar
transfers-interrupted =
    { $count ->
        [one] { $count } transferencia se interrumpió y puede reanudarse.
       *[other] { $count } transferencias se interrumpieron y pueden reanudarse.
    }
transfers-blocked = No iniciada: «{ $other }» está usando los mismos archivos. Vuelva a intentarlo cuando haya terminado.

progress-percent = { $percent } %
progress-left = quedan { $time }
progress-speed = { $size }/s
progress-files = { $done } de { $total } archivos
progress-bytes = { $done } de { $total }

job-pausing = Pausando...
job-paused = En pausa
job-paused-copied = En pausa: { $done } de { $total } copiados
job-preparing = Preparando...
job-deleting = { $done } de { $total } eliminados
job-changing = { $done } de { $total } cambiados
job-relay-right =
    { $kind ->
        [move] Mover { $subject }: { $from } → { $to }
       *[copy] Copiar { $subject }: { $from } → { $to }
    }
job-relay-left =
    { $kind ->
        [move] Mover { $subject }: { $to } ← { $from }
       *[copy] Copiar { $subject }: { $to } ← { $from }
    }
job-resumed = { $title } (reanudada)
job-cancel = Cancelar toda la transferencia
job-cancel-paused = Cancelar la transferencia en pausa
job-pause = Pausar: detener por ahora, conservando lo copiado
job-resume = Reanudar: continuar donde se pausó
job-start-now = Iniciar ahora
job-pause-menu = Pausar la transferencia
item-raise-priority = Subir prioridad
job-retry = Reintentar: continuar donde se detuvo
job-remove = Quitar de la lista

summary-separator = {", "}
summary-failed = { $done } correctos, { $failed } fallidos
summary-cancelled-job = Cancelada: { $done } correctos
summary-deleted =
    { $count ->
        [one] { $count } elemento eliminado
       *[other] { $count } elementos eliminados
    }
summary-copied =
    { $count ->
        [one] { $count } elemento · { $size }
       *[other] { $count } elementos · { $size }
    }
summary-cancelled = { $count } cancelados
summary-skipped = { $count } omitidos
summary-stopped = { $count } detenidos

item-deleted = Eliminado
item-changed = Cambiado
item-not-changed = Sin cambiar (enlace o no elegido)
item-skipped = Omitido: se conservó el archivo existente
item-paused = En pausa
item-paused-slot = En pausa: esperando un hueco de transferencia libre
item-paused-part = En pausa: { $done } de { $total }
item-cancelled = Cancelado
item-stopped = Detenido
item-stopped-delete = Detenido: no eliminado
item-asking = Ya existe: esperando su respuesta
item-waiting = En espera
item-stop-file = Detener este archivo; el resto continúa
item-stop-folder = Detener esta carpeta; el resto continúa
item-pause-file = Pausar este archivo; el resto continúa
item-pause-folder = Pausar los archivos de esta carpeta; el resto continúa
item-resume-file = Reanudar este archivo
item-resume-folder = Reanudar esta carpeta

login-new-site = Nuevo sitio
login-alias-optional = Opcional
login-connecting = Conectando a { $name }...
login-deleted-site = (sitio eliminado)
login-forgotten = Olvidadas
login-deleting-partials = Eliminando archivos parciales...
login-save-failed = No se pueden guardar los sitios: { $error }
login-folder-exists = Ya existe una carpeta «{ $folder }»
login-folder-move-failed = No se puede mover «{ $folder }»: { $error }

login-password-replace = Guardada: escriba para reemplazarla
login-password-dots = •••••••• (guardada)
login-password-not-saved = No guardada
login-password-saved = Contraseña guardada en el llavero
login-password-none = Ninguna contraseña guardada
login-password-saving = Guardando la contraseña en el llavero...

login-ftp-encryption = FTP · { $encryption }
login-way-key = archivo de clave { $key }
login-way-agent = agente SSH
login-way-password = contraseña guardada
login-way-none = ninguna contraseña guardada
login-way-then = {", luego "}

login-key-chooser-title = Archivo de clave privada
login-key-chooser-choose = _Elegir
login-chooser-export = _Exportar
login-chooser-import = _Importar
login-chooser-filter = Exportaciones de sitios (*.json)

login-unfinished-tab = Sin terminar
login-unfinished-tab-count = Sin terminar ({ $count })
login-unfinished-one-site = Marque transferencias de un solo sitio (o de un solo par de sitios) a la vez.
login-unfinished-site-gone = Su sitio se eliminó, así que no puede reanudarse. Descartar la olvida (elimine los archivos parciales a mano).
login-unfinished-then-none = —
login-unfinished-folder = { $folder } ({ $place })
login-unfinished-what =
    { $kind ->
        [move] Mover { $subject }
        [delete] Eliminar { $subject }
        [permissions] Permisos { $subject }
       *[copy] Copiar { $subject }
    }
login-unfinished-saved-unknown = Desconocido (guardado por una versión anterior)

login-title = Iniciar sesión
login-new-folder-tooltip = Nueva carpeta (en la carpeta elegida). Arrastre sitios y carpetas sobre una carpeta para moverlos a ella.
login-rename = Renombrar
login-edit = Editar
login-session = Sesión
login-alias = Alias:
login-alias-tooltip = Un nombre para el sitio, que se muestra en la lista de sitios y en la pestaña de la sesión; si se deja en blanco, se muestra la dirección
login-protocol = Protocolo de archivos:
login-encryption-tooltip = Cómo se cifra la conexión FTP
login-passive = Modo pasivo
login-passive-tooltip = El cliente abre las conexiones de datos (funciona a través de cortafuegos y NAT). Desmárquelo para el modo activo.
login-host = Nombre del host:
login-port = Puerto:
login-user = Nombre de usuario:
login-password = Contraseña:
login-show-password = Mostrar la contraseña
login-save-password = Guardar la contraseña
login-save-password-tooltip = Guardar la contraseña en el llavero del escritorio (cifrada con su contraseña de sesión)
login-key-file = Archivo de clave privada:
login-key-file-placeholder = Ninguno (clave OpenSSH o PuTTY .ppk)
login-browse = Examinar...
login-browse-tooltip = Elegir un archivo de clave privada
login-use-agent = Usar el agente SSH
login-use-agent-tooltip = Probar también las claves del agente SSH del escritorio (como hace ssh)
login-description = Descripción:
login-advanced = Avanzado
login-files-at-once-tooltip = Archivos copiados a la vez. Más puede ser más rápido cuando el servidor limita la velocidad de cada conexión; FTP abre una conexión para cada uno, y algunos servidores solo permiten unas pocas.
login-files-at-once = Archivos a la vez:
login-parts-per-file-tooltip = Máximo de conexiones que puede usar un archivo copiado en multiparte, aparte de «Archivos a la vez», que cuenta archivos enteros. Más puede ser más rápido cuando el servidor limita la velocidad de cada conexión; algunos servidores solo permiten unas pocas.
login-parts-per-file = Partes por archivo:
login-save = Guardar
login-tab-direct = Directo
login-site-to-site-intro = Las copias entre los dos servidores pasan por este equipo. Elija un sitio guardado para cada conexión y luego Iniciar sesión.
login-pair-none = Aún no hay sitios guardados. Guarde uno primero en la pestaña Directo.
login-connection-1 = Conexión 1
login-connection-1-tooltip = Se muestra en el panel izquierdo
login-detail-protocol = Protocolo:
login-detail-address = Dirección:
login-detail-user = Usuario:
login-detail-login = Inicio de sesión:
login-connection-2 = Conexión 2
login-connection-2-tooltip = Se muestra en el panel derecho
login-tab-site-to-site = De sitio a sitio
login-unfinished-intro = Transferencias que no terminaron. Marque las que quiera reanudar: { -app-name } inicia sesión en su sitio con su contraseña o claves guardadas y lo abre donde estaban. Descartar elimina en cambio sus archivos parciales.
login-detail-transfer = Transferencia:
login-detail-from = Desde:
login-detail-to = Hacia:
login-detail-saved = Guardada:
login-detail-then = Al completar:
login-discard-tooltip = Iniciar sesión, eliminar los archivos parciales de las transferencias marcadas y olvidarlas
login-resume-tooltip = Iniciar sesión y continuar las transferencias marcadas donde se detuvieron
login-show-at-startup = Mostrar al iniciar
login-show-at-startup-tooltip = Abrir esta ventana al iniciar { -app-name }
login-import = Importar...
login-import-tooltip = Añadir sitios desde un archivo de exportación de { -app-name }
login-export = Exportar...
login-export-tooltip = Guardar todos los sitios en un archivo para otro equipo
login-login-tooltip = Conectarse al sitio elegido
login-files-at-once-usual = (normalmente { $count })
login-verify = Verificar sumas de comprobación:
login-verify-tooltip = Si se verifican las sumas de comprobación tras cada transferencia hacia o desde este servidor. Solo sumas del servidor: solo donde el servidor puede calcularlas, nunca volviendo a leer el archivo (lo mejor para servidores lentos).
login-verify-same = Igual que en Preferencias
login-verify-checksums = Solo sumas del servidor
login-verify-off = Desactivado
preferences-verify = _Verificar las sumas de comprobación al terminar
preferences-read-back = _Volver a leer archivos de hasta:
preferences-read-back-note = Si un servidor no puede calcular sumas de comprobación, el archivo se vuelve a leer para verificarlo: una segunda transferencia.
read-back-never = Nunca
read-back-any-size = Cualquier tamaño

login-unfinished-none = No hay transferencias sin terminar
login-unfinished-notice =
    { $count ->
        [one] { $count } transferencia no terminó: vea la pestaña Sin terminar
       *[other] { $count } transferencias no terminaron: vea la pestaña Sin terminar
    }
login-unfinished-tick-tooltip = Reanudar o descartar esta transferencia
login-folder-open = Abrir carpeta
login-folder-close = Cerrar carpeta
login-password-saved-tooltip = Contraseña guardada
login-rename-folder = Renombrar carpeta
login-rename-folder-prompt = Nuevo nombre para la carpeta { $folder }:
login-new-folder-prompt = Nombre de la nueva carpeta:
login-new-folder-prompt-in = Nombre de la nueva carpeta en { $folder }:
login-delete-folder = Eliminar carpeta
login-delete-folder-question = ¿Eliminar la carpeta { $folder }?
login-delete-folder-to-top = Los sitios y carpetas que contiene suben al principio de la lista. No se elimina ningún sitio.
login-delete-folder-to-parent = Los sitios y carpetas que contiene pasan a { $folder }. No se elimina ningún sitio.
login-delete-site = Eliminar sitio
login-delete-site-question = ¿Eliminar { $name }?
login-delete-site-with-password = Se eliminarán el sitio y su contraseña guardada (en el llavero). Esta acción no se puede deshacer.
login-delete-site-detail = Se eliminará el sitio. Esta acción no se puede deshacer.
login-exporting = Exportando...
login-importing = Importando...
login-exported =
    { $count ->
        [one] { $count } sitio exportado ({ $passwords } con contraseña) a { $file }
       *[other] { $count } sitios exportados ({ $passwords } con contraseña) a { $file }
    }
login-exported-unreadable = ; no se pudieron leer { $count } contraseñas
login-export-failed = Error al exportar: { $error }
login-imported =
    { $count ->
        [one] { $count } sitio importado ({ $added } nuevos, { $replaced } actualizados, { $passwords } con contraseña)
       *[other] { $count } sitios importados ({ $added } nuevos, { $replaced } actualizados, { $passwords } con contraseña)
    }
login-imported-unstored = ; no se pudieron guardar { $count } contraseñas
login-import-failed = Error al importar: { $error }
login-not-discarded = No descartada: { $reason }
login-discarded =
    { $count ->
        [one] { $count } transferencia descartada: { $deleted ->
            [one] { $deleted } archivo parcial eliminado
           *[other] { $deleted } archivos parciales eliminados
        }
       *[other] { $count } transferencias descartadas: { $deleted ->
            [one] { $deleted } archivo parcial eliminado
           *[other] { $deleted } archivos parciales eliminados
        }
    }
login-password-removed = Contraseña guardada eliminada
login-keyring-error = Llavero: { $error }
login-password-kept = Contraseña no guardada ({ $error }); se queda en el campo para este inicio de sesión
login-pair-needs-password = { $name } necesita una contraseña: guárdela en la pestaña Directo, o use claves SSH

login-ssh-config-section = Configuración SSH ({ $count })
login-ssh-config-section-tooltip = Equipos leídos de ~/.ssh/config
login-ssh-config-reload-tooltip = Recargar ~/.ssh/config
login-ssh-config-reloaded =
    { $count ->
        [one] Se recargó 1 equipo desde ~/.ssh/config
       *[other] Se recargaron { $count } equipos desde ~/.ssh/config
    }
login-ssh-config-load-failed = No se puede leer ~/.ssh/config: { $error }
login-ssh-config-readonly = Solo lectura desde { $source }
login-ssh-config-save-as-site = Guardar como sitio
login-ssh-config-save-as-site-tooltip = Copiar estos datos en un nuevo sitio guardado que pueda editar
login-ssh-config-detail-source = Configuración SSH:
login-ssh-config-detail-jump = ProxyJump:
login-ssh-config-detail-host-key-alias = HostKeyAlias:
login-ssh-config-detail-keys = Archivos de clave:
login-ssh-config-identities-only = { $keys } (IdentitiesOnly)
login-ssh-config-identities-only-none = IdentitiesOnly (sin archivos de clave indicados)
login-ssh-config-proxy-command-unsupported = No se admite ProxyCommand; use ProxyJump o conéctese directamente.
login-ssh-config-protocol = SFTP · Configuración SSH
login-ssh-config-via = { $address } a través de { $jump }
login-ssh-config-tooltip-jump = ProxyJump: { $jump }
login-ssh-config-tooltip-keys = Claves: { $keys }
login-ssh-config-tooltip-source = Desde { $source }

login-waiting-key = Esperando a que compruebe la clave del servidor
login-waiting-certificate = Esperando a que compruebe el certificado del servidor
login-waiting-passphrase = Esperando la frase de contraseña de la clave
login-trust = Confiar y conectar
login-trust-key = Servidor desconocido
login-trust-key-question = ¿Confiar en el servidor { $host }?
login-trust-key-detail =
    Es la primera conexión a este servidor, así que aún no se puede comprobar su identidad. La huella de su clave de host es:

    { $fingerprint }

    Si coincide con la clave real del servidor, confíe en ella: se recordará en ~/.ssh/known_hosts.
login-trust-certificate = Certificado no fiable
login-trust-certificate-question = ¿Confiar en el certificado de { $host }?
login-trust-certificate-detail =
    No se puede verificar el certificado TLS del servidor: { $reason }. Los servidores FTP suelen usar un certificado autofirmado. Su huella es:

    { $fingerprint }

    Si coincide con el certificado real del servidor, confíe en él: se recordará para este servidor.

size-decimal-mark = ,
size =
    { $unit ->
        [b] { $size } B
        [kib] { $size } KiB
        [mib] { $size } MiB
        [gib] { $size } GiB
        [tib] { $size } TiB
        [pib] { $size } PiB
       *[eib] { $size } EiB
    }

log-level-error = Error
log-level-warn = Advertencia
log-level-info = Información
log-level-debug = Depuración
log-level-trace = Rastreo

ftp-encryption-explicit-if-available = Usar FTP sobre TLS explícito si está disponible
ftp-encryption-explicit = Exigir FTP sobre TLS explícito
ftp-encryption-implicit = Exigir FTP sobre TLS implícito
ftp-encryption-none = Usar solo FTP sin cifrar (inseguro)

job-title =
    { $action ->
        [upload] Subir { $what } a { $dest }
        [download] { $dest }escargar { $what } a { $dest }
        [move-to-server] Mover { $what } al servidor, { $dest }
        [move-to-computer] Mover { $what } a este equipo, { $dest }
        [copy-here] Copiar { $what } a { $dest }
        [copy-on-server] Copiar { $what } a { $dest } en el servidor
        [move-here] Mover { $what } a { $dest }
        [move-on-server] Mover { $what } a { $dest } en el servidor
        [copy-other-server] Copiar { $what } a { $dest } en el otro servidor
        [move-other-server] Mover { $what } a { $dest } en el otro servidor
        [delete-here] Eliminar { $what } de este equipo
        [permissions-here] Cambiar los permisos de { $what } en este equipo
        [permissions-on-server] Cambiar los permisos de { $what } en el servidor
       *[delete-on-server] Eliminar { $what } del servidor
    }
job-items =
    { $count ->
        [one] { $count } elemento
       *[other] { $count } elementos
    }

error-cannot =
    { $action ->
        [read] no se puede leer { $path }: { $reason }
        [open] no se puede abrir { $path }: { $reason }
        [write] no se puede escribir { $path }: { $reason }
        [create] no se puede crear { $path }: { $reason }
        [create-folder] no se puede crear la carpeta { $path }: { $reason }
        [delete] no se puede eliminar { $path }: { $reason }
        [delete-folder] no se puede eliminar la carpeta { $path }: { $reason }
        [set-time] no se puede ajustar la hora de { $path }: { $reason }
        [set-permissions] no se pueden cambiar los permisos de { $path }: { $reason }
        [set-owner] no se puede cambiar el propietario de { $path }: { $reason }
        [finish] no se puede terminar { $path }: { $reason }
        [download] no se puede descargar { $path }: { $reason }
        [replace] no se puede reemplazar { $path }: { $reason }
        [access] no se puede acceder a { $path }: { $reason }
       *[make-runnable] no se puede hacer ejecutable { $path }: { $reason }
    }
error-cannot-bare =
    { $action ->
        [read] no se puede leer { $path }
        [open] no se puede abrir { $path }
        [write] no se puede escribir { $path }
        [create] no se puede crear { $path }
        [create-folder] no se puede crear la carpeta { $path }
        [delete] no se puede eliminar { $path }
        [delete-folder] no se puede eliminar la carpeta { $path }
        [set-time] no se puede ajustar la hora de { $path }
        [set-permissions] no se pueden cambiar los permisos de { $path }
        [set-owner] no se puede cambiar el propietario de { $path }
        [finish] no se puede terminar { $path }
        [download] no se puede descargar { $path }
        [replace] no se puede reemplazar { $path }
        [access] no se puede acceder a { $path }
       *[make-runnable] no se puede hacer ejecutable { $path }
    }
error-cannot-rename = no se puede renombrar { $from } como { $to }: { $reason }
error-cannot-rename-bare = no se puede renombrar { $from } como { $to }
error-no-such-item = no existe ese archivo o carpeta
error-sftp-date = { $path } tiene una fecha que SFTP no puede guardar
error-ftp-no-owner = FTP no permite cambiar el propietario de un archivo
error-ftp-no-parts = FTP no puede escribir un archivo por partes
error-source-ended-early = { $path } terminó antes de su tamaño esperado
error-owner-unknown = el servidor no indicó su propietario actual
error-mode-unknown = sus permisos actuales son desconocidos: hay que marcar o desmarcar cada casilla
error-no-such-user = no hay ningún usuario o grupo { $name }

command-no-shell = esta cuenta no puede ejecutar órdenes en el servidor
command-sudo-password = sudo pide una contraseña
command-sudo-wrong-password = sudo no aceptó la contraseña
command-sudo-not-allowed = esta cuenta no puede usar sudo
command-no-sudo = el servidor no tiene sudo
command-sudo-terminal = el sudo del servidor solo funciona desde un terminal
command-no-answer = el servidor no respondió a tiempo
checksum-unsupported = el servidor no puede calcular sumas de comprobación
checksum-no-answer = la respuesta del servidor no contenía ninguna suma de comprobación
ftp-no-transfer-reply = el servidor no confirmó la transferencia en { $seconds } s
verify-mismatch = la suma de comprobación de la copia difiere de la del original: la copia no es lo que se copió
verify-parts-mismatch = algunas partes de la copia siguen difiriendo de lo que se copió, incluso tras copiarlas de nuevo
verify-skipped = omitida por el usuario
item-verifying = Verificando…
item-checking-parts = Verificando las partes…
item-verified = { $size } · verificado
item-not-verified = { $size } · sin verificar
item-not-verified-large = { $size } · sin verificar (archivo grande)
item-skip-check = Omitir la comprobación
item-verify-now = Verificar ahora (vuelve a leer el archivo)
connect-unsupported = las conexiones { $protocol } aún no son compatibles
connect-timeout = { $host } no respondió (tiempo agotado)
connect-network = no se puede conectar a { $host }: { $reason }
connect-unknown-host-key = la clave de host del servidor aún no es conocida ({ $fingerprint })
connect-host-key-changed = ADVERTENCIA: la clave de host de { $host } ha cambiado (línea { $line } de known_hosts). Alguien podría estar interceptando la conexión; se rechaza la conexión.
connect-untrusted-certificate = el certificado del servidor no es de confianza ({ $reason })
connect-password-required = introduzca la contraseña
connect-keys-rejected = el servidor no aceptó la clave SSH; introduzca la contraseña o revise la clave
connect-key-passphrase-required = el archivo de clave { $path } necesita su frase de contraseña
connect-key-unreadable = no se puede usar el archivo de clave { $path }: { $reason }
connect-authentication-failed = inicio de sesión fallido: nombre de usuario, clave o contraseña incorrectos
connect-cancelled = inicio de sesión cancelado
connect-sftp = el servicio de transferencia de archivos (SFTP) del servidor falló: { $reason }
connect-ftp = FTP: { $reason }
connect-host-certificates = los certificados de host no son compatibles
connect-ftp-home = no se puede leer la carpeta personal: { $reason }
connect-ftp-no-tls = el servidor no ofrece cifrado TLS ({ $reply }); elija «{ $choice }» para conectarse sin exigirlo
connect-tls-setup = falló la configuración de TLS: { $reason }
connect-no-authorities = este sistema no tiene autoridades de certificación de confianza
certificate-problem =
    { $reason ->
        [unknown-issuer] no está firmado por una autoridad en la que confíe este equipo
        [expired] ha caducado
        [not-valid-yet] aún no es válido
        [other-name] se emitió para otro nombre de servidor
        [revoked] ha sido revocado
       *[self-signed] está autofirmado
    }
name-empty = introduzca un nombre
name-reserved = «{ $name }» no se puede usar como nombre
name-forbidden-character = un nombre no puede contener «{ $character }»
name-null = un nombre no puede contener un carácter nulo
name-control-characters = un nombre no puede contener caracteres de control
name-trailing-space-or-dot = un nombre no puede terminar en espacio ni en punto
name-windows-device = «{ $name }» es un nombre que Windows reserva para un dispositivo
error-already-exists = { $name } ya existe
error-into-itself = { $name } no puede ir dentro de sí mismo
error-already-there = { $name } ya está en { $folder }
error-parent-not-created = no se pudo crear la carpeta que debe contenerlo
error-folder-there = ya hay una carpeta llamada { $name }
error-items-inside-failed = algunos elementos de su interior fallaron
error-items-inside-not-deleted = algunos elementos de su interior no se eliminaron
error-copied-but = copiado, pero { $reason }
error-not-connected = sin conexión a un servidor
error-not-connected-destination = sin conexión al servidor de destino de las copias
error-not-enough-space = no hay espacio suficiente en { $folder }: la copia necesita { $needed } y hay { $free } libres
error-cannot-copy-root = { $path } no se puede copiar ni eliminar
error-nested-too-deeply = { $path } está anidado demasiado profundo (¿un bucle de enlaces simbólicos?)
update-error-unsigned = la actualización no está firmada con la clave de publicación de { -app-name }
update-error-unreadable = no se puede leer la descripción de la actualización: { $reason }
update-error-unexpected-place = la actualización se descargaría desde un lugar inesperado: { $url }
update-error-cancelled = se canceló la descarga
update-error-failed = falló la descarga: { $reason }
update-error-too-large = la descarga es más grande de lo que indica la versión
update-error-save = no se puede guardar la descarga: { $reason }
update-error-incomplete = la descarga está incompleta ({ $done } de { $total } bytes)
update-error-mismatch = la descarga no coincide con la versión firmada (el SHA-256 es distinto)
update-error-no-key = esta compilación no puede buscar actualizaciones
update-error-bad-key = la clave de publicación integrada está dañada: { $reason }
update-error-unreachable = no se puede acceder a la página de versiones: { $reason }
update-error-description = no se puede leer la descripción de la versión: { $reason }
update-error-version = «{ $version }» no es un número de versión
passphrase-problem-empty = Introduzca la frase de contraseña
passphrase-problem-short = Use al menos { $count } caracteres
passphrase-problem-mismatch = Las frases de contraseña no coinciden
export-error-json = { $path } no es una exportación de sitios válida: { $reason }
export-error-not-export = el archivo no es una exportación de sitios de { -app-name }
export-error-version = versión de exportación no compatible: { $version }
export-error-passphrase-required = se necesita una frase de contraseña para importar las contraseñas guardadas
export-error-wrong-passphrase = frase de contraseña incorrecta, o el archivo ha sido modificado
export-error-settings = ajustes de cifrado no válidos en el archivo: { $reason }
export-error-random = no se pueden generar datos aleatorios: { $reason }
keyring-error-service = error del llavero: { $reason }
keyring-error-not-text = la contraseña guardada no es un texto válido
keyring-error-unsupported = guardar contraseñas aún no es compatible con este sistema
settings-error-invalid = ajustes no válidos en { $path }: { $reason }
folder-error-into-itself = una carpeta no puede ir dentro de sí misma
folder-error-exists = ya existe una carpeta «{ $folder }»

## Actions when complete ("When Done" in the code): on a transfer's copies once every file has arrived.
when-done-not-all = { $count ->
        [one] 1 elemento no se completó
       *[other] { $count } elementos no se completaron
    }
when-done-menu = Acciones al completar
when-done-permissions = Cambiar permisos…
when-done-delete-source = Eliminar el origen…
when-done-rename-title = Renombrar al completar
when-done-rename-prompt = Nuevo nombre para { $name } cuando hayan llegado todos los archivos:
when-done-set = Establecer
when-done-delete-title = Eliminar el origen al completar
when-done-delete-question = ¿Eliminar { $subject } de { $place } al terminar?
when-done-delete-detail = Cuando hayan llegado todos los archivos (y se hayan comprobado), se elimina el original. No se puede deshacer.
when-done-line = Al completar: { $actions }
when-done-badge = Al completar: { $count ->
        [one] 1 acción
       *[other] { $count } acciones
    }
when-done-part-permissions = cambiar permisos
when-done-part-delete = eliminar el origen
when-done-part-rename = renombrar a «{ $name }»
when-done-waiting = espera a que lleguen todos los archivos
when-done-step-permissions = Al completar: cambiando permisos…
when-done-step-delete = Al completar: eliminando el origen…
when-done-step-rename = Al completar: renombrando…
when-done-asking-sudo = Al completar: esperando la contraseña de sudo
when-done-finished = Al completar: hecho
when-done-no-password = no se dio la contraseña de sudo
when-done-failed = Falló la acción al completar: { $reason }
when-done-undo-permissions = Deshacer: cambiar permisos
when-done-undo-delete = Deshacer: eliminar el origen
when-done-waiting-title = En espera
when-done-rename-folder = Renombrar carpeta…
when-done-rename-file = Renombrar archivo…
when-done-undo-rename-folder = Deshacer: renombrar la carpeta a «{ $name }»
when-done-undo-rename-file = Deshacer: renombrar el archivo a «{ $name }»
