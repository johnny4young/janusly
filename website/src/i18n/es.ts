import type { Dictionary } from './en';

export const es: Dictionary = {
  meta: {
    title: 'Janusly — El operador de IA para tus workflows de negocio',
    description:
      'Diseña workflows con IA, ejecútalos sobre una cola durable en PostgreSQL y recupera fallos con la evidencia adjunta. Un solo ejecutable en Go, en tu infraestructura.',
  },
  common: {
    languageSelect: 'Idioma',
    skipToContent: 'Ir al contenido',
    homeAria: 'Inicio de Janusly',
    primaryNav: 'Navegación principal',
    mobileNav: 'Navegación móvil',
    openMenu: 'Abrir menú',
    closeMenu: 'Cerrar menú',
    github: 'GitHub',
    requestAccess: 'Solicitar acceso',
    seeRecoveryCenter: 'Ver el Recovery Center',
    readDocs: 'Leer la documentación',
    talkToUs: 'Hablemos',
    copyCommand: 'Copiar comando',
    copiedCommand: 'Copiado',
  },
  nav: {
    why: 'Por qué Janusly',
    product: 'Producto',
    access: 'Acceso',
    faq: 'Preguntas',
    docs: 'Docs',
  },
  hero: {
    pill: 'Self-hosted · un ejecutable · tu PostgreSQL',
    titleBefore: 'El ',
    titleAccent: 'operador de IA',
    titleAfter: ' para tus workflows de negocio.',
    lede:
      'Janusly convierte la intención en un workflow revisable, comprueba los resultados de negocio declarados y lleva los fallos a una recuperación gobernada. Completar una ejecución no equivale a verificar su resultado. Un binario en Go, en tu infraestructura.',
    note: 'Imagen Docker o un solo binario. PostgreSQL 18. Sin plano de control que alquilar.',
    statusBadge: '2 abiertos',
    screenshotAlt: 'Inicio de Janusly: salud del espacio de trabajo, los fallos que esperan una decisión y la siguiente acción',
    caption: 'Inicio, sobre una organización de ejemplo: salud, lo que te necesita y la siguiente acción, calculados desde tus ejecuciones.',
  },
  trust: {
    ariaLabel: 'Datos de la plataforma',
    binary: 'Un ejecutable en Go',
    postgres: 'PostgreSQL como cola durable',
    mcp: 'Cliente y servidor MCP',
    otel: 'OpenTelemetry integrado',
    credentials: 'Credenciales aisladas por organización',
  },
  why: {
    kicker: 'Por qué Janusly',
    title: 'Diseña, ejecuta, verifica y recupera en un solo lugar.',
    lede:
      'Diseñar, ejecutar, recuperar y operar viven en el mismo runtime: un fallo del martes es un cambio de workflow el miércoles, con la evidencia adjunta.',
    design: {
      title: 'Diseñar',
      body:
        'Describe el resultado. AI Studio compila un brief de intención en un workflow legible, con cada herramienta, credencial y aprobación nombrada antes de que algo corra.',
      tag: 'Brief de intención -> grafo',
    },
    run: {
      title: 'Ejecutar',
      body:
        'Cada paso es una fila en tu PostgreSQL. Arranques idempotentes, workers acotados, despertares por LISTEN/NOTIFY y polling como respaldo, sin un broker aparte que cuidar.',
      tag: 'Cola durable en PostgreSQL',
    },
    recover: {
      title: 'Recuperar',
      body:
        'Los fallos se agrupan por causa. Reintenta uno, lanza una campaña sobre el grupo o valida un borrador de auto-healing sobre un fixture con las escrituras externas suprimidas.',
      tag: 'Fixtures · sin escrituras',
    },
    operate: {
      title: 'Operar',
      body:
        'Presupuestos de IA por workflow, políticas de alertas, un circuit breaker global que pausa cada punto de entrada hasta reanudar, páginas de estado públicas y métricas OpenTelemetry de serie.',
      tag: 'Presupuestos · circuit breaker',
    },
  },
  product: {
    kicker: 'Producto',
    title: 'Lo que ve un operador en una mala mañana.',
    lede: 'Tres superficies, un runtime, sin diagramas: cada pantalla es el producto sobre una organización de demostración.',
    zoomLabel: 'Ampliar',
    closeLightbox: 'Cerrar vista previa',
    screens: {
      recovery: {
        route: '#/recover',
        title: 'Recovery Center',
        caption: 'La cola de pasos fallidos, el grupo al que pertenecen, las campañas de reintento y las propuestas de auto-healing que esperan una decisión.',
        alt: 'Recovery Center de Janusly: la cola de fallos con el panel de automatización abierto',
      },
      studio: {
        route: '#/ai-studio',
        title: 'AI Studio',
        caption: 'Un brief de intención compilado desde una frase, las capacidades a las que se enlaza y una propuesta que lees antes de que sea un borrador.',
        alt: 'AI Studio de Janusly: un brief compilado y una propuesta de workflow',
      },
      activity: {
        route: '#/runs',
        title: 'Actividad',
        caption: 'Ejecuciones y recuperaciones en una sola línea de tiempo, cada una con su estado y la siguiente acción.',
        alt: 'Actividad de Janusly: ejecuciones y casos de recuperación en una tabla cronológica',
      },
    },
  },
  access: {
    kicker: 'Acceso',
    title: 'Evalúa Janusly en tu infraestructura.',
    body: 'Revisa primero el producto, las pruebas y su evidencia. La evaluación o el despliegue requieren permiso previo por escrito; consulta al titular sobre la licencia.',
    cta: 'Consultar acceso en GitHub',
    cardTitle: 'Ruta de evaluación',
    steps: [
      'Revisa el runtime en Go, el esquema de PostgreSQL 18 y la suite de pruebas en GitHub.',
      'Solicita permiso previo por escrito al titular para evaluación o despliegue.',
      'Con autorización, ejecuta en local el recorrido de PagerDuty sin proveedores reales antes de conectar credenciales.',
    ],
    verifyLabel: 'Recorrido local sin proveedores reales',
    verifyCmd: 'make frontend-install && make qualify-pagerduty CONFIRM=reset',
  },
  faq: {
    kicker: 'Preguntas',
    title: 'Lo primero que preguntan los operadores.',
    lede: 'Huella de despliegue, custodia de datos, respaldos deterministas, interoperabilidad MCP e idiomas.',
    securityLink: 'Ver postura de seguridad',
    items: [
      {
        q: '¿Necesito Kubernetes?',
        a: 'No. Un ejecutable sirve la API, la app web, los workers y los bucles de mantenimiento, y PostgreSQL 18 es la única dependencia. Cada release incluye la construcción de una imagen de contenedor.',
      },
      {
        q: '¿Dónde viven mis datos?',
        a: 'El estado y la evidencia de los workflows viven en tu PostgreSQL. Las integraciones y proveedores de IA configurados reciben los datos necesarios para sus llamadas. Las credenciales se cifran en reposo y se excluyen de listados, logs y errores; se usan en llamadas autorizadas al proveedor.',
      },
      {
        q: '¿Qué pasa cuando el proveedor de IA se cae o se acaba el presupuesto?',
        a: 'Las llamadas de IA devuelven un sobre de respaldo determinista ante indisponibilidad o falta de presupuesto. Ese respaldo no prueba que se logró el objetivo: las comprobaciones configuradas pueden rechazarlo o poner en cuarentena los pasos siguientes.',
      },
      {
        q: '¿Puede usar mis herramientas y agentes actuales?',
        a: 'Sí. Janusly es cliente MCP de tus herramientas y servidor MCP que expone tus workflows a los agentes que ya usas.',
      },
      {
        q: '¿Está en español?',
        a: 'El producto se entrega en inglés y español, y este sitio también.',
      },
    ],
  },
  finalCta: {
    title: 'Empieza con un workflow cuyo resultado puedas verificar.',
    body: 'Revisa el recorrido sin proveedores reales y sus límites de evidencia antes de autorizar acciones sobre un servicio real.',
  },
  footer: {
    navAria: 'Navegación del pie de página',
    rights: '© 2026 Janusly · janusly.app',
    docs: 'Docs',
    github: 'GitHub',
    security: 'Seguridad',
    contact: 'Contacto',
  },
};
